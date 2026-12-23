use super::*;
use crate::{
    geom::Rect,
    image,
    test_support::{open_window_with, plain_floating, tablet_event},
};
const BLACK: u32 = 0xff00_0000;

fn answer(gray: &qr::GrayImage, _: &qr::Cancellation) -> Result<Vec<qr::Code>, Failure> {
    assert_eq!(gray.pixels().len(), gray.width() * gray.height());
    Ok(vec![qr::Code::Text(
        "https://example.invalid/\n\0雪".into(),
    )])
}
fn app() -> App {
    let mut app = super::super::tests::app();
    app.qr.review = qr::Review::new(answer);
    app
}
fn decoded(app: &mut App) -> CopyTarget {
    app.qr_request().unwrap();
    app.poll_qr();
    match app.qr_state() {
        State::Single(results) => results.copy_target(0).unwrap(),
        state => panic!("expected one decoded payload, got {state:?}"),
    }
}

#[test]
fn decode_is_read_only_and_copy_requires_a_deliberate_effect_and_native_receipt() {
    let mut app = app();
    app.selection = Some(Rect::new(10, 12, 30, 40));
    let before = app.image.clone();
    let revision = app.document.revision();
    let target = decoded(&mut app);
    assert_eq!(app.image, before);
    assert_eq!(app.document.revision(), revision);
    assert_eq!(app.selection, Some(Rect::new(10, 12, 30, 40)));
    assert!(
        app.effects.is_empty(),
        "decode alone never offers the clipboard"
    );
    assert_eq!(
        app.qr_text_for_copy(&target),
        Some("https://example.invalid/\n\0雪")
    );
    assert!(app.qr_copy(target.clone()));
    assert_eq!(app.qr_copy_state(), &CopyState::Pending(target.clone()));
    assert_eq!(
        app.effects,
        vec![super::super::Effect::OfferQrCopy(target.clone())]
    );
    app.qr_clipboard_offered(target.clone(), false);
    assert_eq!(app.qr_copy_state(), &CopyState::Failed(target.clone()));
    assert!(app.qr_copy(target.clone()));
    app.qr_clipboard_offered(target.clone(), true);
    assert_eq!(app.qr_copy_state(), &CopyState::Copied(target));
}

#[test]
fn live_pixel_identity_rejects_copy_before_any_poll_or_revision_update() {
    let mut app = app();
    let target = decoded(&mut app);
    let revision = app.document.revision();
    app.image
        .fill(Rect::new(0, 0, 1, 1), BLACK, image::Paint::Replace)
        .unwrap();
    assert_eq!(app.document.revision(), revision);
    assert!(app.qr_text_for_copy(&target).is_none());
    assert!(!app.qr_copy(target));
    app.poll_qr();
    assert_eq!(app.qr_state(), &State::Idle);
}

#[test]
fn same_box_reselection_and_document_replacement_revoke_old_copy_targets() {
    let mut app = app();
    app.selection = Some(app.image.bounds());
    let target = decoded(&mut app);
    app.run(super::super::Command::SelectAll);
    assert_eq!(app.selection, Some(app.image.bounds()));
    assert!(app.qr_text_for_copy(&target).is_none());
    let target = decoded(&mut app);
    app.retire_document_context();
    assert!(app.qr_text_for_copy(&target).is_none());
    assert_eq!(app.qr_state(), &State::Idle);
}

/// Answers with the luminance of each pixel of a small picture, so that a test sees what was read.
fn luminance(gray: &qr::GrayImage, _: &qr::Cancellation) -> Result<Vec<qr::Code>, Failure> {
    Ok(vec![qr::Code::Text(format!(
        "{}x{} {:?}",
        gray.width(),
        gray.height(),
        gray.pixels()
    ))])
}

#[test]
fn a_floating_piece_is_read_where_it_floats_and_stays_floating() {
    let mut app = app();
    app.qr.review = qr::Review::new(luminance);
    app.image = Image::new(4, 2, image::WHITE).unwrap();
    // Half of it hangs over the left edge, and one pixel lets the picture through.
    let mut piece = Image::new(2, 2, BLACK).unwrap();
    piece.set(1, 1, image::TRANSPARENT);
    app.floating = Some(plain_floating(piece, -1, 0));
    let before = (
        app.image.clone(),
        app.floating.clone(),
        app.document.revision(),
        app.can_undo(),
    );
    assert!(app.enabled(super::super::Command::ReadQr));
    let read = |app: &mut App| {
        let target = decoded(app);
        app.qr_text_for_copy(&target).unwrap().to_owned()
    };
    assert_eq!(read(&mut app), "4x2 [0, 255, 255, 255, 255, 255, 255, 255]");
    let piece = Image::new(2, 2, BLACK).unwrap();
    app.floating = Some(plain_floating(piece, 2, 1));
    assert_eq!(read(&mut app), "4x2 [255, 255, 255, 255, 255, 255, 0, 0]");
    app.selection = Some(Rect::new(1, 1, 2, 1));
    assert_eq!(read(&mut app), "2x1 [255, 0]", "in the selection too");
    app.selection = None;
    app.floating = before.1.clone();
    assert_eq!(
        (
            app.image.clone(),
            app.floating.clone(),
            app.document.revision(),
            app.can_undo(),
        ),
        before,
        "reading puts nothing down"
    );
}

#[test]
fn moving_settling_or_giving_up_the_piece_revokes_what_was_read_with_it() {
    use super::super::{Command, KeyPress};
    use crate::test_support::{at, moved, named};
    use seeddesk_app_widgets::keys::Key;
    let floating = || {
        let mut app = app();
        app.floating = Some(plain_floating(Image::new(20, 20, BLACK).unwrap(), 30, 40));
        app
    };
    let key = |key| move |app: &mut App| app.key(&named(key));
    type Change = Box<dyn Fn(&mut App)>;
    let changes: Vec<(&str, Change)> = vec![
        (
            "placed elsewhere, before anything hears of it",
            Box::new(|app| app.floating.as_mut().unwrap().x += 1),
        ),
        (
            "other pixels in the same place",
            Box::new(|app| {
                app.floating.as_mut().unwrap().image = Image::new(20, 20, BLACK).unwrap();
            }),
        ),
        ("nudged", Box::new(key(Key::Right))),
        ("put down", Box::new(key(Key::Enter))),
        ("given up", Box::new(key(Key::Escape))),
        ("undone", Box::new(|app| app.run(Command::Undo))),
        (
            "dragged",
            Box::new(|app| {
                let (x, y) = at(app, 35, 45);
                app.pointer_moved(x, y);
                app.pointer_pressed(x, y, false);
                moved(app, 60, 70);
                let (x, y) = at(app, 60, 70);
                app.pointer_released(x, y, 0);
            }),
        ),
    ];
    for (name, change) in &changes {
        let mut app = floating();
        let target = decoded(&mut app);
        assert!(app.qr_text_for_copy(&target).is_some());
        change(&mut app);
        assert!(app.qr_text_for_copy(&target).is_none(), "{name}");
        assert!(!app.qr_copy(target), "{name}");
        app.poll_qr();
        assert_eq!(app.qr_state(), &State::Idle, "{name}");
    }
    // A press that only holds it and lets go moves nothing.
    let mut app = floating();
    let (x, y) = at(&app, 35, 45);
    app.pointer_moved(x, y);
    app.pointer_pressed(x, y, false);
    assert!(!app.qr_can_decode(), "not while it is held");
    app.pointer_released(x, y, 0);
    assert!(app.qr_can_decode());
    let target = decoded(&mut app);
    app.key(&KeyPress::default());
    assert!(app.qr_text_for_copy(&target).is_some());
}

#[test]
fn a_stroke_under_way_is_refused_without_ending_it() {
    use seeddesk_app_window::shell::{TabletToolEventKind, TabletToolId, TabletToolType};
    let mut pen = self::app();
    let position = pen.placement().window_point(30., 30.);
    let mut event = tablet_event(
        TabletToolId(7),
        TabletToolType::Pen,
        TabletToolEventKind::Down { serial: 9 },
        position,
        0.5,
        None,
    );
    event.changed.pressure = true;
    pen.tablet_tool(event);
    let before_read = pen.image.clone();
    let revision = pen.document.revision();
    let undo = pen.can_undo();
    assert_eq!(
        pen.pen.active.as_ref().map(|(tool, _)| *tool),
        Some(event.tool)
    );
    assert!(!pen.qr_can_decode());
    assert_eq!(pen.qr_request(), Err(RequestError::PendingEdits));
    pen.run(super::super::Command::ReadQr);
    assert_eq!(pen.image, before_read);
    assert_eq!(pen.document.revision(), revision);
    assert_eq!(pen.can_undo(), undo);
    assert_eq!(
        pen.pen.active.as_ref().map(|(tool, _)| *tool),
        Some(event.tool)
    );
    assert_eq!(pen.qr_state(), &State::Idle);
    assert!(pen.effects.is_empty());
    event.kind = TabletToolEventKind::Up;
    event.sample.down = false;
    event.sample.pressure = Some(0.);
    pen.tablet_tool(event);
    assert!(pen.pen.active.is_none());
    assert!(pen.qr_can_decode());
    let target = decoded(&mut pen);
    assert!(pen.qr_text_for_copy(&target).is_some());
}

#[test]
fn source_change_between_request_and_completion_rejects_the_reply() {
    let mut app = app();
    app.qr_request().unwrap();
    app.selection = Some(Rect::new(0, 0, 20, 20));
    app.poll_qr();
    assert_eq!(app.qr_state(), &State::Idle);
    assert!(app.effects.is_empty());
}

#[test]
fn replacing_a_same_bounds_mask_rejects_copy_before_poll() {
    let mut app = app();
    app.image = Image::new(3, 3, BLACK).unwrap();
    let first = Arc::new(app.image.flood_area(0, 0, 0).unwrap());
    app.selection = Some(first.bounds());
    app.shape = Some(first);
    let target = decoded(&mut app);
    app.shape = Some(Arc::new(app.image.flood_area(0, 0, 0).unwrap()));
    assert!(app.qr_text_for_copy(&target).is_none());
    assert!(!app.qr_copy(target));
}

#[test]
fn cancel_new_request_and_stale_clipboard_receipts_never_grant_old_copy() {
    let mut app = app();
    let target = decoded(&mut app);
    assert!(app.qr_copy(target.clone()));
    app.qr_cancel();
    app.qr_clipboard_offered(target.clone(), true);
    assert_eq!(app.qr_copy_state(), &CopyState::Idle);
    assert_eq!(app.qr_state(), &State::Cancelled);
    assert!(app.qr_text_for_copy(&target).is_none());
    let newer = decoded(&mut app);
    assert_ne!(target, newer);
    assert!(!app.qr_copy(target));
    assert!(app.qr_copy(newer));
}

#[test]
fn an_empty_qr_result_uses_real_explicit_clipboard_publication_and_its_receipt() {
    let mut window = open_window_with(crate::TITLE, 1100, 760, || {
        let mut app = app();
        app.qr.review = qr::Review::new(|_, _| Ok(vec![qr::Code::Text(String::new())]));
        app
    });
    window.put_text_on_clipboard("previous");
    // An actual publication still needs the serial of deliberate input.
    window.with(|paint, desk| {
        let target = decoded(&mut paint.app);
        assert_eq!(paint.app.qr_text_for_copy(&target), Some(""));
        assert!(paint.app.qr_copy(target.clone()));
        paint.settle_effects(desk);
        assert_eq!(paint.app.qr_copy_state(), &CopyState::Failed(target));
    });
    assert_eq!(window.copied_text().as_deref(), Some("previous"));

    window.press_key(seeddesk_app_widgets::keys::Key::Escape);
    window.with(|paint, desk| {
        let target = decoded(&mut paint.app);
        assert!(paint.app.qr_copy(target.clone()));
        assert_eq!(
            paint.app.qr_copy_state(),
            &CopyState::Pending(target.clone())
        );
        paint.settle_effects(desk);
        assert_eq!(paint.app.qr_copy_state(), &CopyState::Copied(target));
    });
    assert_eq!(window.copied_text(), Some(String::new()));
    assert_eq!(
        window.copied(seeddesk_app_ui::clipboard::TYPES[0]),
        Some(Vec::new())
    );
}

#[test]
fn qr_command_modal_scroll_and_copy_follow_the_real_window_route() {
    use seeddesk_app_window::shell::Application;
    let expected = format!("{}\n\0雪", "complete QR payload\n".repeat(180));
    // The native decoder has its own real-process fixtures. This fixture
    // controls the result and exercises the actual window and clipboard.
    fn long_answer(_: &qr::GrayImage, _: &qr::Cancellation) -> Result<Vec<qr::Code>, Failure> {
        Ok(vec![qr::Code::Text(format!(
            "{}\n\0雪",
            "complete QR payload\n".repeat(180)
        ))])
    }
    let mut window = open_window_with(crate::TITLE, 560, 420, || {
        let mut app = app();
        app.qr.review = qr::Review::new(long_answer);
        app
    });
    let original = window.app.image.clone();
    window.with(|paint, desk| {
        let id = paint.window;
        assert!(Application::commands(paint, id)
            .commands
            .iter()
            .any(|entry| entry.action == super::super::Command::ReadQr as u32 && entry.enabled));
        assert!(Application::command(
            paint,
            desk,
            id,
            super::super::Command::ReadQr as u32
        ));
        paint.app.poll_qr();
    });
    let placed = window
        .app
        .qr_panel
        .layout(&window.app, &window.text, window.app.layout().window)
        .unwrap();
    assert!(placed.frame.message_max_scroll > 0);
    for button in &placed.frame.buttons {
        assert_eq!(
            button.intersect(window.app.layout().window),
            *button,
            "all answers stay reachable"
        );
    }
    window.press_key(seeddesk_app_widgets::keys::Key::End);
    let scrolled = window
        .app
        .qr_panel
        .layout(&window.app, &window.text, window.app.layout().window)
        .unwrap();
    assert!(
        scrolled.frame.message_first > 0,
        "keyboard scroll reaches the rest of the payload"
    );
    let index = scrolled
        .answers
        .iter()
        .position(|a| *a == crate::qr_panel::Answer::Copy)
        .unwrap();
    let area = scrolled.frame.buttons[index];
    window.click(
        f64::from(area.x + area.width / 2),
        f64::from(area.y + area.height / 2),
    );
    window.with(|paint, desk| paint.settle_effects(desk));
    assert_eq!(window.copied_text(), Some(expected));
    assert_eq!(window.app.image, original);
    window.press_key(seeddesk_app_widgets::keys::Key::Escape);
    assert!(!crate::qr_panel::QrPanel::is_open(window.app.qr_state()));
    assert_eq!(window.app.image, original);
}

#[test]
fn the_review_marks_direction_changes_and_invisible_characters_but_not_letters() {
    const HIDDEN: &str = "invoice\u{202e}fdp.exe\u{200b}é雪ж";
    fn hidden(_: &qr::GrayImage, _: &qr::Cancellation) -> Result<Vec<qr::Code>, Failure> {
        Ok(vec![qr::Code::Text(HIDDEN.into())])
    }
    let mut app = app();
    app.qr.review = qr::Review::new(hidden);
    let target = decoded(&mut app);
    let (_, shown) = app.qr_panel.words(&app);
    // The override would show the rest of its line reversed and the
    // zero-width space would show nothing; both are named instead, while
    // the accented and non-Latin letters stand as they are.
    assert!(
        shown.contains("invoice\\u{202e}fdp.exe\\u{200b}é雪ж"),
        "{shown:?}"
    );
    assert!(!shown.contains('\u{202e}') && !shown.contains('\u{200b}'));
    // Copy still takes exactly what the code holds.
    assert_eq!(app.qr_text_for_copy(&target), Some(HIDDEN));
}

/// On a screen twice as dense the window keeps its logical size, and so does
/// everything about the panel: where it is painted, pressed and described.
#[test]
fn the_panel_is_painted_pressed_scrolled_and_described_in_one_place_on_a_dense_screen() {
    fn long_answer(_: &qr::GrayImage, _: &qr::Cancellation) -> Result<Vec<qr::Code>, Failure> {
        Ok(vec![qr::Code::Text("dense payload\n".repeat(180))])
    }
    let mut window = open_window_with(crate::TITLE, 640, 480, || {
        let mut app = app();
        app.qr.review = qr::Review::new(long_answer);
        app
    });
    window.set_scale(2);
    let dimmed = window.frame();
    let corner = (638, 478);
    let before = dimmed.at(corner.0, corner.1);
    window.with(|paint, desk| {
        paint.app.read_qr_codes();
        paint.app.poll_qr();
        desk.redraw(paint.window);
    });
    let placed = window.app.qr_panel_layout(&window.text).unwrap().frame;
    let panel = placed.panel;
    assert!((panel.x + panel.width / 2 - 320).abs() <= 1, "{panel:?}");
    assert!((panel.y + panel.height / 2 - 240).abs() <= 1, "{panel:?}");
    let frame = window.frame();
    assert_ne!(
        frame.at(corner.0, corner.1),
        before,
        "the whole window dims"
    );
    let face = seeddesk_app_widgets::theme::role_dialog();
    assert_eq!(frame.at(panel.right() - 4, panel.bottom() - 4), face);

    let copy = *placed.buttons.last().unwrap();
    let described = window.inspect(copy.middle().0, copy.middle().1).unwrap();
    assert_eq!(described["nodes"][2]["label"], "Copy");
    let inventory = crate::inspect::inventory(&window.app, &window.text, 256);
    let node = inventory
        .nodes
        .iter()
        .find(|node| node.label == "Copy")
        .unwrap();
    let shown = &node.region.spans[0].rectangle;
    let units = seeddesk_app_drawing::widget::SCENE_UNITS_PER_PIXEL;
    assert_eq!((shown.x, shown.y), (copy.x * units, copy.y * units));

    let track = placed.message_bar.track;
    let at = f64::from(track.x) + f64::from(track.width) / 2.0;
    window.drag(
        (at, f64::from(placed.message_bar.thumb.y + 3)),
        (at, f64::from(track.bottom() - 2)),
        4,
    );
    let scrolled = window.app.qr_panel_layout(&window.text).unwrap().frame;
    assert!(
        scrolled.message_first > 0,
        "the scrollbar follows the pointer"
    );
    window.click_in(copy);
    window.with(|paint, desk| paint.settle_effects(desk));
    assert_eq!(window.copied_text(), Some("dense payload\n".repeat(180)));
    let close = placed.buttons[0];
    window.click_in(close);
    assert!(!window.app.qr_open());
}

fn window_reading(
    decode: fn(&qr::GrayImage, &qr::Cancellation) -> Result<Vec<qr::Code>, Failure>,
) -> seeddesk_app_window::shell::test::TestWindow<crate::Paint> {
    let mut window = open_window_with(crate::TITLE, 700, 500, || {
        let mut app = app();
        app.qr.review = qr::Review::new(decode);
        app
    });
    window.with(|paint, desk| {
        paint.app.read_qr_codes();
        paint.app.poll_qr();
        desk.redraw(paint.window);
    });
    window
}

#[test]
fn control_c_copies_the_code_on_show_and_says_whether_marks_were_left_out() {
    use seeddesk_app_window::shell::test::CTRL;
    use seeddesk_app_window::shell::{Application, Keysym};
    fn codes(_: &qr::GrayImage, _: &qr::Cancellation) -> Result<Vec<qr::Code>, Failure> {
        Ok(vec![
            qr::Code::Text("plain words".into()),
            qr::Code::Text("BEGIN:VCARD\r\nFN:Ada\r\nEND:VCARD".into()),
            qr::Code::Unreadable,
        ])
    }
    let mut window = window_reading(codes);
    let shown = |window: &seeddesk_app_window::shell::test::TestWindow<crate::Paint>| {
        window.app.qr_panel.words(&window.app).1
    };
    let copy = window.with(|paint, _| {
        Application::commands(paint, paint.window)
            .commands
            .into_iter()
            .find(|entry| entry.name == "Copy")
            .unwrap()
    });
    assert!(!copy.shortcuts.is_empty(), "the palette names the keys");
    window.chord(CTRL, Keysym::c);
    assert_eq!(window.copied_text().as_deref(), Some("plain words"));
    assert_eq!(shown(&window), "plain words\n\nCopied to the clipboard.");

    window.press_key(seeddesk_app_widgets::keys::Key::Right);
    assert_eq!(
        shown(&window),
        "BEGIN:VCARD↵\nFN:Ada↵\nEND:VCARD",
        "each of its lines ends once"
    );
    window.chord(CTRL, Keysym::c);
    assert_eq!(
        window.copied_text().as_deref(),
        Some("BEGIN:VCARD\r\nFN:Ada\r\nEND:VCARD")
    );
    assert!(
        shown(&window).ends_with("Copied the original text, including the marked characters."),
        "{}",
        shown(&window)
    );

    window.press_key(seeddesk_app_widgets::keys::Key::Right);
    window.put_text_on_clipboard("kept");
    window.chord(CTRL, Keysym::c);
    assert_eq!(
        window.copied_text().as_deref(),
        Some("kept"),
        "nothing to copy of a code that cannot be read"
    );
    assert!(window.app.qr_open());
}

#[test]
fn turning_to_another_code_gives_enter_back_to_that_codes_own_answer() {
    use crate::qr_panel::Answer;
    use seeddesk_app_widgets::keys::Key;
    fn codes(_: &qr::GrayImage, _: &qr::Cancellation) -> Result<Vec<qr::Code>, Failure> {
        Ok(vec![
            qr::Code::Unreadable,
            qr::Code::Text("second".into()),
            qr::Code::Unreadable,
        ])
    }
    let mut window = window_reading(codes);
    let placed = |window: &seeddesk_app_window::shell::test::TestWindow<crate::Paint>| {
        window.app.qr_panel_layout(&window.text).unwrap()
    };
    // The first cannot be read, so Enter goes on; the second can, so Enter copies it.
    window.press_key(Key::Enter);
    assert_eq!(placed(&window).answers.last(), Some(&Answer::Copy));
    // The keyboard stands on Next when it is pressed; the code it turns to starts afresh.
    window
        .press_key(Key::Tab)
        .press_key(Key::Tab)
        .press_key(Key::Tab);
    window.press_key(Key::Enter);
    let state = window.app.qr_state();
    assert!(!window.app.qr_panel.answer_enabled(state, Answer::Next));
    assert_eq!(window.copied_text(), None, "it was Next, not Copy");
    // Nothing follows the last one, which cannot be read either: Enter closes the panel.
    window.press_key(Key::Enter);
    assert!(!window.app.qr_open());
}
