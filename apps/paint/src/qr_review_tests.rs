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

#[test]
fn pending_floating_piece_is_refused_without_landing_or_mutating_it() {
    let mut app = app();
    app.floating = Some(plain_floating(Image::new(2, 2, BLACK).unwrap(), 3, 4));
    let before = app.image.clone();
    let piece = app.floating.clone();
    let revision = app.document.revision();
    assert!(!app.qr_can_decode());
    assert_eq!(app.qr_request(), Err(RequestError::PendingEdits));
    assert_eq!(app.floating, piece);
    assert_eq!(app.image, before);
    assert_eq!(app.document.revision(), revision);
    assert_eq!(app.qr_state(), &State::Idle);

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
        .layout(
            &window.app,
            &window.text,
            window.app.layout().window,
            window.app.scale,
        )
        .unwrap();
    assert!(placed.frame.message_max_scroll > 0);
    for button in &placed.device.buttons {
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
        .layout(
            &window.app,
            &window.text,
            window.app.layout().window,
            window.app.scale,
        )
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
    let area = scrolled.device.buttons[index];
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
