use super::*;
use crate::shell::test::{TestWindow, ALT};
use crate::shell::{Keysym, Window};

const MANIFEST: &str = "schema = 1\nid = \"sample\"\ntitle = \"Sample app\"\n";
const INVENTORY: &str = r#"{"schema":2,"notices":{"second":{"origins":["z-library: LICENSE"],"text":"Copyright Z\nPermission Z\nEnd Z"},"first":{"origins":["a-font: COPYRIGHT","another-font: LICENSE"],"text":"Copyright A\nPermission A\nEnd A"}}}"#;

fn info() -> Info {
    Info {
        manifest: MANIFEST,
        version: "2.3.4",
        license: "MIT",
        inventory: INVENTORY,
        icon: None,
        component: component(MANIFEST),
    }
}

fn view(page: Page) -> TestWindow<View> {
    let view = View::new(
        info().details().unwrap(),
        page,
        "app-commit",
        Some("seeddesk-commit"),
    )
    .unwrap();
    TestWindow::open(
        info().component,
        Window::new(view.title(), 720, 560),
        |_, _| view,
    )
}

fn paint(view: &mut TestWindow<View>, width: i32, height: i32, scale: i32) -> Vec<u8> {
    view.resize(width, height).set_scale(scale);
    view.repaint().pixels
}

#[test]
fn metadata_is_from_the_app_manifest_and_not_a_source_directory() {
    let details = info().details().unwrap();
    assert_eq!(details.title, "Sample app");
    assert_eq!(details.version, "2.3.4");
    assert_eq!(details.license, "MIT");
    assert_eq!(component(MANIFEST), info().component);
    assert_eq!(
        property(
            "title = 'A # quoted name' # comment\n[table]\ntitle = 'wrong'",
            "title"
        )
        .unwrap(),
        Some("A # quoted name".into())
    );
    assert_eq!(
        property("title = \"Quoted \\\"name\\\"\" # comment", "title").unwrap(),
        Some("Quoted \"name\"".into())
    );
    assert_eq!(property("[table]\ntitle = 'wrong'", "title").unwrap(), None);
}

#[test]
fn commands_follow_the_notice_page_and_focused_button() {
    let mut view = view(Page::Notice(0));
    let table = view.command_table();
    assert!(!table.get(Action::Previous).unwrap().enabled);
    assert!(table.get(Action::Next).unwrap().enabled);
    assert_eq!(
        table.menu([Action::Back])[0]
            .item()
            .unwrap()
            .detail
            .as_deref(),
        Some("Escape, Shift+Escape")
    );
    view.key(Keysym::Return);
    assert_eq!(view.page, Page::Notice(0)); // Disabled Previous stays disabled through Enter.
    view.key(Keysym::Tab);
    view.key(Keysym::Return);
    assert_eq!(view.page, Page::Notice(1));
    assert!(!view.command_table().get(Action::Next).unwrap().enabled);
    view.key(Keysym::Escape);
    assert_eq!(view.page, Page::Summary);
}

#[test]
fn every_inventory_notice_keeps_all_its_origins_and_full_text() {
    let details = info().details().unwrap();
    assert_eq!(details.notices.len(), 2);
    assert_eq!(
        details.notices[0].origins,
        ["a-font: COPYRIGHT", "another-font: LICENSE"]
    );
    assert_eq!(details.notices[0].text, "Copyright A\nPermission A\nEnd A");
    assert_eq!(details.notices[1].text, "Copyright Z\nPermission Z\nEnd Z");
    let mut view = view(Page::Summary);
    assert!(view.message().contains("Version 2.3.4"));
    assert!(view.message().contains("App build: app-commit"));
    assert!(view
        .message()
        .contains("Built against SeedDesk: seeddesk-commit"));
    view.act(Action::Notices);
    assert!(view.message().ends_with("Copyright A\nPermission A\nEnd A"));
    view.act(Action::Next);
    assert!(view.message().ends_with("Copyright Z\nPermission Z\nEnd Z"));
    view.act(Action::Next);
    assert_eq!(view.page, Page::Notice(1));
    view.act(Action::Previous);
    view.act(Action::Previous);
    assert_eq!(view.page, Page::Notice(0));
}

#[test]
fn an_open_about_window_refreshes_counts_without_rewriting_its_identity_or_notices() {
    use crate::regional::{with_preferences, Preferences, Region};
    let mut view = view(Page::Summary);
    view.details.notices = (0..1234)
        .map(|_| Notice {
            origins: vec!["sample-library: LICENSE".into()],
            text: "Copyright 2026\nPermission to use version 2.3.4".into(),
        })
        .collect();
    let mut frames = Vec::new();
    for (region, count) in [(Region::Germany, "1.234"), (Region::UnitedStates, "1,234")] {
        with_preferences(
            &Preferences {
                region: Some(region),
                ..Preferences::default()
            },
            || {
                let message = view.message();
                assert!(message.ends_with(&format!("Third-party notices: {count}")));
                assert!(message.contains("Version 2.3.4"));
                assert!(message.contains("App build: app-commit"));
                assert!(message.contains("Built against SeedDesk: seeddesk-commit"));
                frames.push(view.repaint().pixels);
                view.with(|app, desk| {
                    app.page = Page::Notice(1233);
                    app.appearance_changed(desk, true);
                });
                assert_eq!(
                    view.title(),
                    format!("Third-party notices — {count} of {count}")
                );
                assert!(view
                    .message()
                    .ends_with("Copyright 2026\nPermission to use version 2.3.4"));
                view.key(Keysym::Escape);
            },
        );
    }
    assert_ne!(frames[0], frames[1]);
}

#[test]
fn invalid_inventory_and_an_icon_mismatch_are_explicit_errors() {
    let mut info = info();
    info.inventory = "{}";
    assert!(info.details().is_err());
    info.inventory = r#"{"schema":3,"notices":{}}"#;
    assert!(info.details().unwrap_err().contains("unsupported"));
    info.inventory = INVENTORY;
    info.icon = Some(("wrong.png", b"no picture"));
    assert!(info.details().unwrap_err().contains("icon"));
}

#[test]
fn the_help_menu_opens_about_and_keys_reach_notices_and_return() {
    let mut view = view(Page::Help);
    paint(&mut view, 720, 560, 1);
    let (_, placed) = view.menu();
    let row = placed.rows[0];
    let answer = view
        .at(
            f64::from(row.x + row.width / 2),
            f64::from(row.y + row.height / 2),
        )
        .unwrap();
    assert_eq!(answer.nodes.last().unwrap().role, "menu-item");
    view.key(Keysym::new(0xff0d));
    assert_eq!(view.page, Page::Summary);
    view.key_press(0xff0d, false, true);
    assert_eq!(
        view.page,
        Page::Summary,
        "holding Enter cannot agree to the next page"
    );
    view.key(Keysym::new(0xff0d));
    assert_eq!(view.page, Page::Notice(0));
    view.key(Keysym::new(0xff1b));
    assert_eq!(view.page, Page::Summary);
    view.key(Keysym::new(0xff1b));
    assert!(view.closed);
}

#[test]
fn a_notice_written_on_windows_shows_its_lines_without_boxes() {
    let mut view = view(Page::Notice(1));
    view.details.notices[1].text = "Permission is granted\r\n\r\nto any person\r\nEnd".into();
    paint(&mut view, 720, 560, 1);
    let lines: Vec<_> = view
        .layout()
        .lines
        .into_iter()
        .map(|(_, line)| line)
        .collect();
    assert_eq!(
        lines,
        [
            "z-library: LICENSE",
            "",
            "Permission is granted",
            "",
            "to any person",
            "End"
        ]
    );
}

#[test]
fn a_long_notice_is_wrapped_once_however_the_pointer_moves_and_scrolls() {
    let mut view = view(Page::Notice(0));
    view.details.notices[0].text = "Permission is hereby granted to any person. ".repeat(400);
    paint(&mut view, 720, 560, 1);
    let wrapped = view.wrapping.kept().expect("the painted notice's lines");
    for step in 0..10 {
        view.move_to(100.0 + f64::from(step), 300.0);
    }
    view.wheel(1, false);
    view.key(Keysym::new(0xff56));
    view.repaint();
    assert!(std::rc::Rc::ptr_eq(
        &wrapped,
        &view.wrapping.kept().expect("still kept")
    ));
    paint(&mut view, 640, 560, 1);
    assert!(
        !std::rc::Rc::ptr_eq(&wrapped, &view.wrapping.kept().expect("rewrapped")),
        "a narrower window wraps the notice again"
    );
}

#[test]
fn long_notices_can_be_read_to_the_end_and_paint_at_two_scales() {
    let mut view = view(Page::Notice(0));
    view.details.notices[0].text = (0..100)
        .map(|n| format!("Notice line {n}\n"))
        .collect::<String>()
        + "FINAL COPYRIGHT LINE";
    for scale in [1, 2] {
        paint(&mut view, 480, 360, scale);
        let first = view.layout().lines;
        assert!(!first
            .iter()
            .any(|(_, line)| line.contains("FINAL COPYRIGHT LINE")));
        view.key(Keysym::new(0xff57));
        paint(&mut view, 480, 360, scale);
        assert!(view
            .layout()
            .lines
            .iter()
            .any(|(_, line)| line.contains("FINAL COPYRIGHT LINE")));
        view.key(Keysym::new(0xff50));
        assert_eq!(view.scroll.offset(), 0);
    }
}

#[test]
fn an_app_without_notices_cannot_choose_a_disabled_button() {
    let mut view = view(Page::Summary);
    view.details.notices.clear();
    view.act(Action::Notices);
    assert_eq!(view.page, Page::Summary);
    view.key(Keysym::new(0xff0d));
    assert!(!view.closed);
    view.key(Keysym::new(0xff09));
    view.key(Keysym::new(0xff0d));
    assert!(view.closed);
}

#[test]
fn menu_commands_queue_a_request_without_opening_a_real_window() {
    assert!(take_request().is_none());
    show(info());
    let (embedded, page) = take_request().unwrap();
    assert_eq!(page, Page::Summary);
    assert_eq!(embedded.details().unwrap().title, "Sample app");
    assert!(take_request().is_none());
    help(info());
    assert_eq!(take_request().unwrap().1, Page::Help);
}

#[test]
fn manifest_unicode_escapes_and_literal_backslashes_are_read() {
    assert_eq!(
        property(r#"title = "Smile \U0001F642" # comment"#, "title").unwrap(),
        Some("Smile 🙂".into())
    );
    assert_eq!(
        property(r#"icon = 'art\app.png'"#, "icon").unwrap(),
        Some(r"art\app.png".into())
    );
    assert!(property(r#"title = "bad \UFFFFFFFF""#, "title").is_err());
}

#[test]
fn the_summary_paints_and_reports_its_embedded_icon() {
    let mut view = view(Page::Summary);
    view.details.icon = Some(picture::Picture::new(2, 2, vec![0xff45_cdad; 4]).unwrap());
    for scale in [1, 2] {
        let painted = paint(&mut view, 720, 560, scale);
        let content = view.layout().content;
        let (x, y) = (content.x + 32, content.y + 32);
        let offset = ((y * scale * 720 * scale + x * scale) * 4) as usize;
        assert_eq!(&painted[offset..offset + 4], &0xff45_cdad_u32.to_le_bytes());
        let answer = view.at(f64::from(x), f64::from(y)).unwrap();
        assert_eq!(answer.nodes.last().unwrap().role, "image");
        assert_eq!(answer.nodes.last().unwrap().label, "App icon");
    }
}

#[test]
fn the_help_shortcut_keeps_typing_modifiers_and_repeats_out() {
    use smithay_client_toolkit::seat::keyboard::{KeyEvent, Keysym, Modifiers};
    let event = KeyEvent {
        time: 1,
        raw_code: 35,
        keysym: Keysym::h,
        utf8: Some("h".into()),
    };
    let mut key = Key {
        command: None,
        event: &event,
        modifiers: seeddesk_ui::TextFieldModifiers::default(),
        seat: Modifiers::default(),
        repeat: false,
    };
    assert!(!help_key(&key));
    key.modifiers.alt = true;
    assert!(help_key(&key));
    key.repeat = true;
    assert!(!help_key(&key));
    key.repeat = false;
    key.modifiers.control = true;
    assert!(!help_key(&key));
    key.modifiers.control = false;
    key.modifiers.logo = true;
    assert!(!help_key(&key));
}

#[test]
fn choosing_about_in_a_compact_menu_hands_over_after_that_menu_closes() {
    let next = Rc::new(Cell::new(None));
    let mut view = view(Page::Help);
    view.next_window = Some(next.clone());
    paint(&mut view, 400, 80, 1);
    assert!(view.menu().1.panel.bottom() <= 80);
    view.key(Keysym::new(0xff0d));
    assert!(view.closed);
    assert_eq!(next.take(), Some(Page::Summary));
    assert_eq!(next.take(), None);
}

#[test]
fn a_pointer_can_open_about_read_notices_and_close_the_shell_window() {
    let mut view = view(Page::Help);
    // The last surface lives until the app is dropped. Keep another window
    // open so the shell destroys this one while the fixture remains readable.
    let other = view.with(|_, desk| desk.open(Window::new("Another window", 720, 560)).unwrap());
    let about_row = view.menu().1.rows[0];
    view.click_in(about_row);
    assert_eq!(view.page, Page::Summary);
    let notice_button = view.layout().buttons[0];
    view.click_in(notice_button);
    assert_eq!(view.page, Page::Notice(0));
    view.key(Keysym::Escape);
    assert_eq!(view.page, Page::Summary);
    let close_button = view.layout().buttons[1];
    view.click_in(close_button);
    assert!(view.closed);
    assert!(!view.is_open(view.window()));
    assert!(view.is_open(other));
}

#[test]
fn the_shell_opens_help_before_sending_the_letter_to_an_app() {
    use crate::test_harness::TestApp;
    assert!(take_request().is_none());
    let mut app = TestWindow::open(info().component, Window::new("Sample", 320, 240), |_, _| {
        TestApp::new(Vec::new())
            .with_about(info())
            .on_key(|keys, _, _, key| {
                keys.push(key.keysym());
                false
            })
    });
    app.key(Keysym::h);
    assert_eq!(app.state, [Keysym::h.raw()]);
    app.chord(ALT, Keysym::h);
    assert_eq!(app.state, [Keysym::h.raw()]);
    let (metadata, page) = take_request().expect("the shell's Help request");
    assert_eq!(metadata.component, info().component);
    assert_eq!(page, Page::Help);
    assert!(app.is_open(app.window()));
}

#[test]
fn notice_scrolling_has_one_extent_for_keys_wheel_resize_and_the_thumb() {
    for scale in [1, 2] {
        let mut view = view(Page::Notice(0));
        view.details.notices[0].text = (0..80).map(|n| format!("Notice line {n}\n")).collect();
        paint(&mut view, 480, 360, scale);
        let first = view.layout();
        assert!(!first.message_bar.thumb.is_empty());
        assert_eq!(first.message_bar.thumb.y, first.message_bar.track.y);
        let thumb = first.message_bar.thumb;
        let payload = view
            .at(f64::from(thumb.centre_x()), f64::from(thumb.centre_y()))
            .unwrap();
        assert!(payload.nodes.iter().any(|n| n.role == "scrollbar"));
        view.key(Keysym::End);
        let end = view.layout();
        assert_eq!(view.scroll.offset(), end.message_extent.furthest());
        assert_eq!(
            end.message_bar.thumb.bottom(),
            end.message_bar.track.bottom()
        );
        view.key(Keysym::Up);
        assert_eq!(
            view.scroll.offset(),
            end.message_extent.furthest() - 3 * end.message_line_height
        );
        view.key(Keysym::End).wheel(-1, false);
        assert_eq!(
            view.scroll.offset(),
            end.message_extent.furthest() - 3 * end.message_line_height
        );
        view.key(Keysym::End).key(Keysym::Page_Up);
        assert_eq!(
            view.scroll.offset(),
            end.message_extent.furthest() - (end.lines.len() - 1).max(1) * end.message_line_height
        );
        view.key(Keysym::End).resize(480, 620);
        let enlarged = view.layout();
        assert_eq!(view.scroll.offset(), enlarged.message_extent.furthest());
        view.key(Keysym::Up);
        assert_eq!(
            view.scroll.offset(),
            enlarged.message_extent.furthest() - 3 * enlarged.message_line_height
        );
        view.resize(480, 2000);
        assert_eq!(view.scroll.offset(), 0);
        assert!(view.layout().message_bar.thumb.is_empty());
        view.resize(480, 360);
        assert_eq!(view.layout().message_first, 0);
        view.details.notices[0].text.clear();
        view.key(Keysym::End).key(Keysym::Up).wheel(-1, false);
        assert_eq!(view.scroll.offset(), 0);
        assert!(view.layout().message_bar.thumb.is_empty());
    }
}

#[test]
fn a_notice_scrollbar_press_stays_its_own_on_a_button_release() {
    for scale in [1, 2] {
        let mut view = view(Page::Notice(0));
        view.details.notices[0].text = (0..80).map(|n| format!("Notice line {n}\n")).collect();
        paint(&mut view, 480, 360, scale);
        let placed = view.layout();
        let track = placed.message_bar.track;
        view.click(f64::from(track.centre_x()), f64::from(track.bottom() - 1));
        assert!(view.scroll.offset() > 0);
        assert_eq!(view.page, Page::Notice(0));
        view.key(Keysym::Home);
        let placed = view.layout();
        let thumb = placed.message_bar.thumb;
        view.hover(thumb)
            .press(BTN_LEFT)
            .move_to(f64::from(track.centre_x()), f64::from(track.bottom() - 1));
        assert!(view.scroll.offset() > 0);
        let close = view.layout().buttons.last().copied().unwrap();
        view.hover(close).release(BTN_LEFT);
        assert!(!view.closed);
        assert_eq!(view.page, Page::Notice(0));
        let thumb = view.layout().message_bar.thumb;
        view.hover(thumb).press(BTN_LEFT).leave();
        assert!(!view.scroll.held());
    }
}
