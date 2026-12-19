use super::*;
use crate::frontend::headless::HeadlessMutator;

fn open_chooser() -> (HeadlessMutator, usize) {
    let mut window = HeadlessMutator::open();
    window.focus();
    let chat = window.store_chat(&"c".repeat(32));
    window.mutator.transition_active_chat(Some(chat));
    window
        .mutator
        .template_store
        .save("Alpha", "First message")
        .unwrap();
    window
        .mutator
        .template_store
        .save("Beta", "Second message")
        .unwrap();
    window.mutator.templates = window.mutator.template_store.load().unwrap();
    window.mutator.open_template_picker();
    assert!(matches!(
        window.mutator.template_dialog,
        Some(TemplateDialog::Choosing { .. })
    ));
    (window, chat)
}

fn field(window: &HeadlessMutator) -> &TemplateMessageField {
    match window.mutator.template_dialog.as_ref() {
        Some(TemplateDialog::Choosing {
            message: Some(field),
            ..
        }) => field,
        _ => panic!("the chooser shows no message field"),
    }
}

fn chooser_error(window: &HeadlessMutator) -> Option<&str> {
    match window.mutator.template_dialog.as_ref() {
        Some(TemplateDialog::Choosing { error, .. }) => error.as_deref(),
        _ => None,
    }
}

fn stored(window: &HeadlessMutator, name: &str) -> Option<String> {
    window
        .mutator
        .template_store
        .load()
        .unwrap()
        .into_iter()
        .find(|template| template.name == name)
        .map(|template| template.text)
}

fn click_message_end(window: &mut HeadlessMutator) {
    let layout = window.mutator.template_message_layout().unwrap();
    window.click((
        f64::from(layout.left + layout.width - 1),
        f64::from(layout.top + 2),
    ));
}

fn let_the_save_fall_due(window: &mut HeadlessMutator) {
    window.advance(TEMPLATE_MESSAGE_SAVE_DELAY);
    window.mutator.poll_template_message_save();
    window.settle_filesystem();
}

#[test]
fn writing_in_the_chooser_saves_the_message_without_a_save_press() {
    seeddesk_test_seal::seal_test!();
    let (mut window, _) = open_chooser();
    assert_eq!(field(&window).name, "Alpha");
    assert!(!window.mutator.writing_template_message());

    click_message_end(&mut window);
    assert!(window.mutator.writing_template_message());
    assert!(
        window.mutator.caret_field_open(),
        "the field being written in holds the caret"
    );
    assert_eq!(field(&window).editor.caret(), "First message".len());
    window.type_text(" and more");
    assert_eq!(field(&window).editor.text(), "First message and more");
    assert_eq!(
        window.mutator.templates[0].text, "First message and more",
        "the window's own copy follows every change"
    );
    assert_eq!(
        stored(&window, "Alpha").as_deref(),
        Some("First message"),
        "typing is not a save per key"
    );

    let_the_save_fall_due(&mut window);
    assert_eq!(
        stored(&window, "Alpha").as_deref(),
        Some("First message and more")
    );
    assert!(window.mutator.template_message_save.is_none());
    assert!(window.mutator.writing_template_message());

    shift_key(&mut window, Keysym::Return);
    window.type_text("Line two");
    assert_eq!(
        field(&window).editor.text(),
        "First message and more\nLine two"
    );
    window.press_key(Keysym::Return, None);
    assert!(window.mutator.template_dialog.is_none());
    let chat = window.mutator.active_chat.unwrap();
    assert_eq!(
        window.mutator.chats[chat].chat.input.text(),
        "First message and more\nLine two"
    );
    // Using the template was leaving its field, so its writing was saved
    // without waiting for the delay.
    window.settle_filesystem();
    assert_eq!(
        stored(&window, "Alpha").as_deref(),
        Some("First message and more\nLine two")
    );
}

#[test]
fn closing_the_chooser_saves_at_once_and_an_emptied_message_keeps_its_last_words() {
    seeddesk_test_seal::seal_test!();
    let (mut window, _) = open_chooser();
    click_message_end(&mut window);
    window.type_text("!");
    window.press_key(Keysym::Escape, None);
    assert!(window.mutator.template_dialog.is_none());
    window.settle_filesystem();
    assert_eq!(stored(&window, "Alpha").as_deref(), Some("First message!"));

    window.mutator.open_template_picker();
    window.settle_filesystem();
    assert_eq!(field(&window).editor.text(), "First message!");
    window.press_key(Keysym::Tab, None);
    assert!(window.mutator.writing_template_message());
    window.ctrl_key(Keysym::a);
    window.press_key(Keysym::BackSpace, None);
    assert_eq!(field(&window).editor.text(), "");
    assert!(
        chooser_error(&window).is_some_and(|error| error.contains("empty message is not saved")),
        "{:?}",
        chooser_error(&window)
    );
    assert_eq!(window.mutator.templates[0].text, "First message!");
    assert!(window.mutator.template_message_save.is_none());
    let_the_save_fall_due(&mut window);
    assert_eq!(stored(&window, "Alpha").as_deref(), Some("First message!"));

    window.type_text("Fresh start");
    assert_eq!(chooser_error(&window), None);
    window.mutator.close_template_dialog();
    window.settle_filesystem();
    assert_eq!(stored(&window, "Alpha").as_deref(), Some("Fresh start"));
}

#[test]
fn the_field_keeps_its_template_while_the_pointer_crosses_the_rows() {
    seeddesk_test_seal::seal_test!();
    let (mut window, _) = open_chooser();
    let rows = crate::template_chooser_layout(
        window.mutator.sidebar_width,
        window.mutator.width,
        window.mutator.height,
        0,
        window.mutator.templates.len(),
    )
    .rows;
    let (_, beta_row, _) = rows[1];
    let over_beta = (
        f64::from(beta_row.x + 12),
        f64::from(beta_row.y + beta_row.height / 2),
    );

    window.mutator.update_pointer_position(Some(over_beta));
    assert_eq!(field(&window).name, "Beta");
    click_message_end(&mut window);
    window.type_text(" edited");
    window.mutator.update_pointer_position(Some(over_beta));
    let (_, alpha_row, _) = rows[0];
    window.mutator.update_pointer_position(Some((
        f64::from(alpha_row.x + 12),
        f64::from(alpha_row.y + alpha_row.height / 2),
    )));
    assert_eq!(
        field(&window).name,
        "Beta",
        "the template being written stays in the pane"
    );
    assert_eq!(field(&window).editor.text(), "Second message edited");

    // Handing the keyboard back to the rows lets the pointer move the pane
    // on, and moving on saves what was written at once.
    window.press_key(Keysym::Tab, None);
    assert!(!window.mutator.writing_template_message());
    window.mutator.update_pointer_position(Some((
        f64::from(alpha_row.x + 14),
        f64::from(alpha_row.y + alpha_row.height / 2),
    )));
    assert_eq!(field(&window).name, "Alpha");
    window.settle_filesystem();
    assert_eq!(
        stored(&window, "Beta").as_deref(),
        Some("Second message edited")
    );
    assert_eq!(stored(&window, "Alpha").as_deref(), Some("First message"));
}

#[test]
fn deleting_a_template_drops_the_message_still_waiting_to_be_saved() {
    seeddesk_test_seal::seal_test!();
    let (mut window, _) = open_chooser();
    click_message_end(&mut window);
    window.type_text(" unsaved");
    assert!(window.mutator.template_message_save.is_some());
    window.mutator.delete_template(0);
    window.settle_filesystem();
    assert_eq!(stored(&window, "Alpha"), None);
    assert!(window.mutator.template_message_save.is_none());
    let_the_save_fall_due(&mut window);
    assert_eq!(
        stored(&window, "Alpha"),
        None,
        "a save of the deleted template's message never brings it back"
    );
    assert_eq!(field(&window).name, "Beta");
    assert!(!window.mutator.writing_template_message());
}

#[test]
fn the_message_field_moves_its_caret_by_rows_and_scrolls_a_long_message() {
    seeddesk_test_seal::seal_test!();
    let (mut window, _) = open_chooser();
    // Over a message that fits its field, the wheel walks the rows as it
    // does everywhere else on the card.
    let pane = window.mutator.template_message_layout().unwrap().pane;
    window.wheel(middle(pane), 1);
    assert_eq!(field(&window).name, "Beta");
    let long = (0..200)
        .map(|line| format!("Line {line}"))
        .collect::<Vec<_>>()
        .join("\n");
    window.mutator.template_store.save("Alpha", &long).unwrap();
    window.mutator.close_template_dialog();
    window.mutator.templates = window.mutator.template_store.load().unwrap();
    window.mutator.open_template_picker();
    let layout = window.mutator.template_message_layout().unwrap();
    assert!(
        window
            .mutator
            .template_message_scrollbar()
            .unwrap()
            .thumb()
            .is_some(),
        "a message longer than the pane has a scrollbar to show it"
    );

    let inside = (f64::from(layout.left - 3), f64::from(layout.top + 4));
    window.wheel(inside, 3);
    assert_eq!(field(&window).scroll, 3);
    assert_eq!(window.mutator.previewed_template(), Some(0));

    // A press places the caret among the rows it could see, without the
    // field jumping back to where its caret stood before, and Page Down then
    // travels a page.
    window.click(inside);
    assert_eq!(field(&window).scroll, 3);
    assert!(window.mutator.writing_template_message());
    assert_eq!(field(&window).editor.caret(), long.find("Line 3").unwrap());
    window.press_key(Keysym::Page_Down, None);
    let page = layout.rows - 1;
    assert_eq!(
        field(&window).editor.caret(),
        long.find(&format!("Line {}", 3 + page)).unwrap()
    );
    let caret_row = 3 + page;
    let first = field(&window).scroll;
    assert!(
        (first..first + layout.rows).contains(&caret_row),
        "the caret's row {caret_row} is among the rows from {first}"
    );
    window.press_key(Keysym::Down, None);
    window.press_key(Keysym::End, None);
    assert_eq!(
        field(&window).editor.caret(),
        long.find(&format!("Line {}", 5 + page)).unwrap() - 1
    );
}

#[test]
fn failed_template_save_retains_the_edit_across_refresh_reopen_and_retry() {
    seeddesk_test_seal::seal_test!();
    let (mut window, _) = open_chooser();
    click_message_end(&mut window);
    window.type_text(" retained edit");
    let text = field(&window).editor.text().to_owned();
    // Deliver the worker's failed write at the same completion boundary as
    // the production callback, without depending on filesystem permissions.
    window.mutator.template_message_save = None;
    window.mutator.finish_template_message_save(
        "Alpha",
        &text,
        Err(io::Error::new(io::ErrorKind::PermissionDenied, "read-only destination").into()),
    );
    assert!(field(&window).unsaved);
    assert!(chooser_error(&window)
        .unwrap()
        .contains("read-only destination"));
    assert!(window.mutator.unsaved_template_messages["Alpha"]
        .retry_at
        .is_none());
    window.mutator.close_template_dialog();
    window
        .mutator
        .template_store
        .save("Alpha", "external refresh")
        .unwrap();
    window.mutator.next_template_poll = seeddesk_core::clock::behaviour();
    window.mutator.poll_templates();
    window.settle_filesystem();
    assert_eq!(window.mutator.templates[0].text, text);
    window.mutator.open_template_picker();
    assert_eq!(field(&window).editor.text(), text);
    assert!(field(&window).unsaved);
    window.mutator.retry_template_message_saves();
    window.settle_filesystem();
    assert_eq!(stored(&window, "Alpha").as_deref(), Some(text.as_str()));
    assert!(!field(&window).unsaved);
    assert!(window.mutator.unsaved_template_messages.is_empty());
}

#[test]
fn template_save_completions_keep_each_templates_unsaved_warning() {
    seeddesk_test_seal::seal_test!();
    let (mut window, _) = open_chooser();
    click_message_end(&mut window);
    window.type_text(" Alpha edit");
    let alpha = field(&window).editor.text().to_owned();
    window.mutator.template_message_save = None;
    window.mutator.end_template_message_writing();
    window.mutator.move_template_choice(1);
    assert_eq!(field(&window).name, "Beta");
    click_message_end(&mut window);
    window.type_text(" Beta edit");
    let beta = field(&window).editor.text().to_owned();
    window.mutator.template_message_save = None;
    window.mutator.finish_template_message_save(
        "Beta",
        &beta,
        Err(io::Error::new(io::ErrorKind::PermissionDenied, "Beta destination").into()),
    );
    let beta_error = chooser_error(&window).unwrap().to_owned();
    window.mutator.finish_template_message_save(
        "Alpha",
        &alpha,
        Err(io::Error::new(io::ErrorKind::PermissionDenied, "Alpha destination").into()),
    );
    assert_eq!(chooser_error(&window), Some(beta_error.as_str()));
    assert!(window
        .mutator
        .notice
        .as_ref()
        .unwrap()
        .contains("Alpha destination"));
    window
        .mutator
        .finish_template_message_save("Alpha", &alpha, Ok(()));
    assert!(window.mutator.notice.is_none());
    assert_eq!(chooser_error(&window), Some(beta_error.as_str()));
    assert!(field(&window).unsaved);
    window.mutator.end_template_message_writing();
    window.mutator.move_template_choice(-1);
    assert_eq!(field(&window).name, "Alpha");
    assert!(!field(&window).unsaved);
    assert!(chooser_error(&window).is_none());
}

#[test]
fn an_older_save_completion_does_not_mark_a_newer_template_edit_saved() {
    seeddesk_test_seal::seal_test!();
    let (mut window, _) = open_chooser();
    click_message_end(&mut window);
    window.type_text(" old");
    let older = field(&window).editor.text().to_owned();
    window
        .mutator
        .unsaved_template_messages
        .get_mut("Alpha")
        .unwrap()
        .saving = true;
    window.type_text(" newer");
    window
        .mutator
        .finish_template_message_save("Alpha", &older, Ok(()));
    assert!(field(&window).unsaved);
    assert_eq!(
        window.mutator.unsaved_template_messages["Alpha"]
            .text
            .as_ref(),
        "First message old newer"
    );
    window.mutator.retry_template_message_saves();
    window.settle_filesystem();
    assert_eq!(
        stored(&window, "Alpha").as_deref(),
        Some("First message old newer")
    );
    assert!(!field(&window).unsaved);
}

#[test]
fn temporary_template_save_failures_retry_and_an_empty_edit_survives_reopening() {
    seeddesk_test_seal::seal_test!();
    let (mut window, _) = open_chooser();
    click_message_end(&mut window);
    window.type_text(" transient edit");
    let text = field(&window).editor.text().to_owned();
    window.mutator.template_message_save = None;
    window.mutator.finish_template_message_save(
        "Alpha",
        &text,
        Err(io::Error::new(io::ErrorKind::WouldBlock, "temporary busy destination").into()),
    );
    assert!(window.mutator.unsaved_template_messages["Alpha"]
        .retry_at
        .is_some());
    let_the_save_fall_due(&mut window);
    assert_eq!(stored(&window, "Alpha").as_deref(), Some(text.as_str()));
    assert!(!field(&window).unsaved);
    window.ctrl_key(Keysym::a);
    window.press_key(Keysym::BackSpace, None);
    assert!(field(&window).unsaved);
    window.mutator.close_template_dialog();
    window.mutator.open_template_picker();
    assert_eq!(field(&window).editor.text(), "");
    assert!(field(&window).unsaved);
    assert_eq!(stored(&window, "Alpha").as_deref(), Some(text.as_str()));
}

#[test]
fn large_template_pastes_are_measured_in_slices_and_saved_whole() {
    seeddesk_test_seal::seal_test!();
    let (mut window, _) = open_chooser();
    window.mutator.begin_template_message_writing();
    window.ctrl_key(Keysym::a);
    let text = format!("{}END", "x ".repeat(1024 * 1024 + 1));
    window.mutator.insert_template_message_text(&text, false);
    assert_eq!(field(&window).editor.text(), text);
    let layout = window.mutator.template_message_layout().unwrap();
    assert!(
        field(&window)
            .layout
            .layout(
                &window.mutator.font,
                &text,
                layout.width,
                crate::hover_card_text_size()
            )
            .loading
    );
    field(&window)
        .layout
        .cache
        .borrow_mut()
        .advance_permitted(&window.mutator.font, &text, &[], 4096)
        .unwrap();
    window.press_key(Keysym::Left, None);
    assert_eq!(
        field(&window).editor.caret(),
        text.len() - 1,
        "input is served between layout slices"
    );
    while field(&window).layout.cache.borrow().geometry.loading {
        field(&window)
            .layout
            .cache
            .borrow_mut()
            .advance_permitted(&window.mutator.font, &text, &[], 4096)
            .unwrap();
    }
    assert_eq!(
        field(&window).layout.cache.borrow().geometry.lines,
        layout.lines(&window.mutator.font, &text)
    );
    let_the_save_fall_due(&mut window);
    assert!(!field(&window).unsaved);
    assert_eq!(stored(&window, "Alpha").unwrap(), text);
    window.mutator.close_template_dialog();
    window.mutator.templates = window.mutator.template_store.load().unwrap();
    window.mutator.open_template_picker();
    assert_eq!(field(&window).editor.text(), text);
}

#[test]
fn arrows_cross_a_soft_wrap_from_a_row_a_click_placed_the_caret_on() {
    seeddesk_test_seal::seal_test!();
    let (mut window, _) = open_chooser();
    window.mutator.begin_template_message_writing();
    window.ctrl_key(Keysym::a);
    let text = "wrapping words keep going ".repeat(12);
    window.mutator.insert_template_message_text(&text, false);
    let layout = window.mutator.template_message_layout().unwrap();
    let _ = field(&window).layout.layout(
        &window.mutator.font,
        &text,
        layout.width,
        crate::hover_card_text_size(),
    );
    while field(&window).layout.cache.borrow().geometry.loading {
        field(&window)
            .layout
            .cache
            .borrow_mut()
            .advance_permitted(&window.mutator.font, &text, &[], 4096)
            .unwrap();
    }
    let lines = field(&window).layout.cache.borrow().geometry.lines.clone();
    assert!(lines.len() >= 2, "the message wraps: {lines:?}");
    assert_eq!(lines[0].end, lines[1].start, "a soft wrap");
    let wrap = lines[0].end;
    // A click just before the wrap names the first row as the caret's.
    match window.mutator.template_dialog.as_mut() {
        Some(TemplateDialog::Choosing {
            message: Some(field),
            ..
        }) => {
            field.editor.place_caret(wrap - 1, false);
            field.line_start = Some(lines[0].start);
        }
        _ => panic!("the chooser shows no message field"),
    }
    let standing = |window: &HeadlessMutator| {
        let field = field(window);
        (field.editor.caret_position(), field.caret_line(&lines))
    };
    let at = |byte, affinity| seeddesk_ui::text_layout::Caret { byte, affinity };
    use seeddesk_ui::text_layout::Affinity;
    window.press_key(Keysym::Right, None);
    assert_eq!(standing(&window), (at(wrap, Affinity::Trailing), 0));
    window.press_key(Keysym::Right, None);
    assert_eq!(
        standing(&window),
        (at(wrap, Affinity::Leading), 1),
        "the clicked row no longer holds a caret an arrow moved on"
    );
    window.press_key(Keysym::Left, None);
    assert_eq!(standing(&window), (at(wrap, Affinity::Trailing), 0));
}

fn manual_template_window() -> (
    HeadlessMutator,
    super::super::filesystem::FilesystemExecutor,
) {
    let (mut window, _) = open_chooser();
    window.settle_filesystem();
    click_message_end(&mut window);
    window.settle_filesystem();
    let executor = window.take_disk_queue();
    (window, executor)
}

#[test]
fn a_publication_during_a_template_read_survives_the_older_result() {
    seeddesk_test_seal::seal_test!();
    let (mut window, executor) = manual_template_window();
    window.mutator.template_dialog = None;
    window.mutator.readiness.templates = true;
    window.mutator.template_store_retry = true;
    window.mutator.next_template_poll = seeddesk_core::clock::behaviour();
    window.mutator.poll_templates();
    let older = executor.execute_next().unwrap();
    window
        .mutator
        .template_store
        .save("During read", "new publication")
        .unwrap();
    window.dispatch_notifications();
    window.mutator.poll_templates();
    assert!(window.mutator.readiness.templates);
    assert!(
        executor.execute_next().is_none(),
        "the first read still owns its slot"
    );
    executor.deliver(older);
    window.mutator.poll_filesystem();
    assert!(
        window.mutator.readiness.templates,
        "an old result cannot spend a newer invalidation"
    );
    window.mutator.poll_templates();
    step_disk(&mut window, &executor);
    assert!(window
        .mutator
        .templates
        .iter()
        .any(|row| row.name == "During read"));
    assert!(!window.mutator.readiness.templates);
}

#[test]
fn close_drains_the_template_edit_that_superseded_a_held_save() {
    seeddesk_test_seal::seal_test!();
    let (mut window, executor) = manual_template_window();
    window.type_text(" A");
    window.mutator.flush_template_message_save();
    let older = executor.execute_next().unwrap();
    window.type_text(" B");
    window.mutator.close_window();
    assert!(!window.mutator.exit);
    assert!(window.mutator.workers.filesystem.close_requested);
    executor.deliver(older);
    window.mutator.poll_filesystem();
    assert!(!window.mutator.exit);
    assert!(field(&window).unsaved);
    assert!(window.mutator.unsaved_template_messages["Alpha"].saving);
    let newer = executor.execute_next().unwrap();
    assert!(executor.execute_next().is_none());
    executor.deliver(newer);
    window.mutator.poll_filesystem();
    window.settle_draft_store();
    assert!(window.mutator.exit);
    assert!(window.mutator.unsaved_template_messages.is_empty());
    assert!(!field(&window).unsaved);
    assert_eq!(
        stored(&window, "Alpha").as_deref(),
        Some("First message A B")
    );
    assert!(executor.execute_next().is_none());
}

#[test]
fn close_drains_a_further_edit_written_during_its_followup_save() {
    seeddesk_test_seal::seal_test!();
    let (mut window, executor) = manual_template_window();
    window.type_text(" A");
    window.mutator.flush_template_message_save();
    let older = executor.execute_next().unwrap();
    window.type_text(" B");
    window.mutator.close_window();
    executor.deliver(older);
    window.mutator.poll_filesystem();
    let second = executor.execute_next().unwrap();
    window.type_text(" C");
    executor.deliver(second);
    window.mutator.poll_filesystem();
    assert!(!window.mutator.exit);
    let latest = executor.execute_next().unwrap();
    assert!(executor.execute_next().is_none());
    executor.deliver(latest);
    window.mutator.poll_filesystem();
    window.settle_draft_store();
    assert!(window.mutator.exit);
    assert_eq!(
        stored(&window, "Alpha").as_deref(),
        Some("First message A B C")
    );
}

#[test]
fn close_waits_for_an_earlier_template_delete_before_deciding_what_to_save() {
    seeddesk_test_seal::seal_test!();
    let (mut window, executor) = manual_template_window();
    window.type_text(" A");
    window.mutator.flush_template_message_save();
    let older = executor.execute_next().unwrap();
    window.type_text(" B");
    window.mutator.delete_template(0);
    window.mutator.close_window();
    executor.deliver(older);
    window.mutator.poll_filesystem();
    assert!(!window.mutator.exit);
    let deleted = executor.execute_next().unwrap();
    assert!(
        executor.execute_next().is_none(),
        "B must not be queued behind the delete"
    );
    executor.deliver(deleted);
    window.mutator.poll_filesystem();
    window.settle_draft_store();
    assert!(window.mutator.exit);
    assert!(window.mutator.unsaved_template_messages.is_empty());
    assert_eq!(stored(&window, "Alpha"), None);
    assert!(executor.execute_next().is_none());
}

#[test]
fn failed_close_template_write_keeps_the_latest_edit_and_an_explicit_retry_saves_it() {
    seeddesk_test_seal::seal_test!();
    let (mut window, executor) = manual_template_window();
    window.type_text(" A");
    window.mutator.flush_template_message_save();
    let older = executor.execute_next().unwrap();
    window.type_text(" B");
    window.mutator.close_window();
    executor.deliver(older);
    window.mutator.poll_filesystem();
    let directory = window
        .mutator
        .chat_store
        .shared_state_directory
        .join(CHAT_TEMPLATE_DIRECTORY_NAME);
    let retained = directory.with_extension("retained");
    fs::rename(&directory, &retained).unwrap();
    seeddesk_atomic_file::write(&directory, b"inject a non-directory destination").unwrap();
    step_disk(&mut window, &executor);
    assert!(!window.mutator.exit);
    assert!(!window.mutator.workers.filesystem.close_requested);
    assert!(field(&window).unsaved);
    assert_eq!(field(&window).editor.text(), "First message A B");
    assert!(chooser_error(&window).unwrap().contains("Could not save"));
    assert!(executor.execute_next().is_none());
    fs::remove_file(&directory).unwrap();
    fs::rename(&retained, &directory).unwrap();
    assert_eq!(stored(&window, "Alpha").as_deref(), Some("First message A"));
    window.mutator.close_window();
    assert!(!window.mutator.exit);
    step_disk(&mut window, &executor);
    window.settle_draft_store();
    assert!(window.mutator.exit);
    assert_eq!(
        stored(&window, "Alpha").as_deref(),
        Some("First message A B")
    );
}

#[test]
fn refused_close_template_admission_keeps_the_editor_until_retry() {
    seeddesk_test_seal::seal_test!();
    let (mut window, executor) = manual_template_window();
    drop(executor);
    window.type_text(" retained");
    window.mutator.close_window();
    assert!(!window.mutator.exit);
    assert!(!window.mutator.workers.filesystem.close_requested);
    assert_eq!(field(&window).editor.text(), "First message retained");
    assert!(field(&window).unsaved);
    assert!(!window.mutator.unsaved_template_messages["Alpha"].saving);
    // A fresh queue in place of the one whose worker went away.
    let executor = window.take_disk_queue();
    window.mutator.close_window();
    step_disk(&mut window, &executor);
    window.settle_draft_store();
    assert!(window.mutator.exit);
    assert_eq!(
        stored(&window, "Alpha").as_deref(),
        Some("First message retained")
    );
}

#[test]
fn uncertain_idle_template_save_cancels_close_and_retains_an_explicit_retry() {
    seeddesk_test_seal::seal_test!();
    let (mut window, executor) = manual_template_window();
    window.type_text(" retained after worker panic");
    window
        .mutator
        .unsaved_template_messages
        .get_mut("Alpha")
        .unwrap()
        .saving = true;
    window.mutator.close_window();
    assert!(!window.mutator.exit);
    assert!(!window.mutator.workers.filesystem.close_requested);
    assert!(chooser_error(&window).unwrap().contains("known outcome"));
    assert_eq!(
        field(&window).editor.text(),
        "First message retained after worker panic"
    );
    assert!(executor.execute_next().is_none());
    window.mutator.close_window();
    step_disk(&mut window, &executor);
    window.settle_draft_store();
    assert!(window.mutator.exit);
    assert_eq!(
        stored(&window, "Alpha").as_deref(),
        Some("First message retained after worker panic")
    );
}

#[test]
fn close_drains_all_retained_template_edits_in_capacity_sized_batches() {
    seeddesk_test_seal::seal_test!();
    let (mut window, executor) = manual_template_window();
    for n in 0..130 {
        window.mutator.unsaved_template_messages.insert(
            format!("T{n:03}"),
            super::super::state::UnsavedTemplateMessage {
                text: Arc::new(format!("whole latest message {n}")),
                error: None,
                retry_at: None,
                saving: false,
            },
        );
    }
    window.mutator.close_window();
    for _ in 0..128 {
        step_disk(&mut window, &executor);
        assert!(!window.mutator.exit);
    }
    assert_eq!(window.mutator.unsaved_template_messages.len(), 2);
    for _ in 0..2 {
        step_disk(&mut window, &executor);
    }
    window.settle_draft_store();
    assert!(window.mutator.exit);
    assert!(window.mutator.unsaved_template_messages.is_empty());
    assert!(executor.execute_next().is_none());
    let saved = window.mutator.template_store.load().unwrap();
    for n in 0..130 {
        let name = format!("T{n:03}");
        assert_eq!(
            saved
                .iter()
                .find(|template| template.name == name)
                .unwrap()
                .text,
            format!("whole latest message {n}")
        );
    }
}

#[test]
fn close_with_current_template_text_does_not_save_it_again() {
    seeddesk_test_seal::seal_test!();
    let (mut window, executor) = manual_template_window();
    window.mutator.close_window();
    window.settle_draft_store();
    assert!(window.mutator.exit);
    assert!(executor.execute_next().is_none());
    assert_eq!(stored(&window, "Alpha").as_deref(), Some("First message"));
}

#[test]
fn a_read_only_catalog_entry_can_be_used_but_not_edited_or_deleted() {
    seeddesk_test_seal::seal_test!();
    let (mut window, chat) = open_chooser();
    window.mutator.templates[0].read_only = true;
    let before = field(&window).editor.text().to_owned();
    window.mutator.begin_template_message_writing();
    assert!(!window.mutator.writing_template_message());
    window.mutator.delete_template(0);
    assert_eq!(window.mutator.templates.len(), 2);
    assert!(chooser_error(&window).is_none());
    assert_eq!(field(&window).editor.text(), before);
    window.mutator.use_template(0);
    assert_eq!(
        window.mutator.chats[chat].chat.input.text(),
        "First message"
    );
}

#[test]
fn transient_catalog_refresh_retries_without_a_new_publication_revision() {
    seeddesk_test_seal::seal_test!();
    let (mut window, _) = open_chooser();
    window.mutator.template_dialog = None;
    window.mutator.template_store_revision = window.mutator.template_store.revision();
    window.mutator.template_store_retry = true;
    window.mutator.templates.clear();
    window.mutator.next_template_poll = seeddesk_core::clock::behaviour();
    window.mutator.poll_templates();
    window.settle_filesystem();
    assert_eq!(window.mutator.templates.len(), 2);
    assert!(!window.mutator.template_store_retry);
    assert!(window.mutator.template_store_error.is_none());
}

#[test]
fn startup_keeps_a_mixed_template_catalog_usable_and_read_only_without_writes() {
    seeddesk_test_seal::seal_test!();
    let (temporary, repository) = test_repository();
    let chats = ChatStore::open(&repository).unwrap();
    let templates = ChatTemplateStore::open(&chats.shared_state_directory).unwrap();
    templates.save("Alpha", "valid message").unwrap();
    let directory = chats
        .shared_state_directory
        .join(crate::templates::CHAT_TEMPLATE_DIRECTORY_NAME);
    seeddesk_atomic_file::write(
        directory.join(format!("{}.json", "b".repeat(64))),
        br#"{"schema":1,"name":"Recovered","text":"disk-loaded read-only message"}"#,
    )
    .unwrap();
    seeddesk_atomic_file::write(
        directory.join(format!("{}.json", "a".repeat(64))),
        b"{broken",
    )
    .unwrap();
    let bytes = || {
        fs::read_dir(&directory)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                (entry.file_name(), fs::read(entry.path()).unwrap())
            })
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    let before = bytes();

    let mut window = HeadlessMutator::open_with_guardian(temporary, repository);
    assert_eq!(
        window
            .mutator
            .templates
            .iter()
            .map(|row| (row.name.as_str(), row.text.as_str(), row.read_only))
            .collect::<Vec<_>>(),
        vec![
            ("Alpha", "valid message", false),
            ("Recovered", "disk-loaded read-only message", true)
        ]
    );
    assert!(window
        .mutator
        .template_store_error
        .as_ref()
        .unwrap()
        .starts_with("2 saved templates could not be read."));
    assert_eq!(bytes(), before, "startup only reads the catalog");
    window.focus();
    let chat = window.store_chat(&"c".repeat(32));
    window.mutator.transition_active_chat(Some(chat));
    window.mutator.open_template_picker();
    window.mutator.move_template_choice(1);
    assert_eq!(field(&window).name, "Recovered");
    let existing_error = chooser_error(&window).map(str::to_owned);
    window.press_key(Keysym::Tab, None);
    assert!(!window.mutator.writing_template_message());
    window.type_text("x");
    assert_eq!(
        field(&window).editor.text(),
        "disk-loaded read-only message"
    );
    assert!(!field(&window).unsaved);
    window.press_key(Keysym::Delete, None);
    assert_eq!(window.mutator.templates.len(), 2);
    assert_eq!(chooser_error(&window), existing_error.as_deref());
    assert!(window.mutator.notice.is_none());
    window.press_key(Keysym::Return, None);
    assert_eq!(
        window.mutator.chats[chat].chat.input.text(),
        "disk-loaded read-only message"
    );
    window.settle_filesystem();
    assert_eq!(
        bytes(),
        before,
        "Use and refused edits keep every file unchanged"
    );
}

#[test]
fn a_window_adopts_a_mixed_catalog_reports_it_once_and_accepts_a_later_publication() {
    seeddesk_test_seal::seal_test!();
    let (mut window, _) = open_chooser();
    window.mutator.template_dialog = None;
    let store = window.mutator.template_store.clone();
    let directory = window
        .mutator
        .chat_store
        .shared_state_directory
        .join(crate::templates::CHAT_TEMPLATE_DIRECTORY_NAME);
    let damaged = directory.join(format!("{}.json", "a".repeat(64)));
    let misplaced = directory.join(format!("{}.json", "b".repeat(64)));
    seeddesk_atomic_file::write(&damaged, b"{broken").unwrap();
    seeddesk_atomic_file::write(
        &misplaced,
        br#"{"schema":1,"name":"Recovered","text":"kept message"}"#,
    )
    .unwrap();
    window.mutator.template_store_retry = true;
    window.mutator.next_template_poll = seeddesk_core::clock::behaviour();
    window.mutator.poll_templates();
    window.settle_filesystem();
    assert_eq!(window.mutator.templates.len(), 3);
    assert!(window
        .mutator
        .templates
        .iter()
        .any(|row| row.name == "Recovered" && row.read_only));
    let first = window.mutator.template_store_error.clone().unwrap();
    assert!(first.starts_with("2 saved templates could not be read."));
    assert!(!window.mutator.template_store_retry);
    // A permanent problem does not re-read records just because a timer ticks.
    fs::remove_file(&damaged).unwrap();
    for _ in 0..3 {
        window.advance(CHAT_TEMPLATE_POLL_INTERVAL);
        window.mutator.poll_templates();
        window.settle_filesystem();
        assert_eq!(window.mutator.template_store_error.as_ref(), Some(&first));
    }
    store.save("Later", "new usable message").unwrap();
    window.dispatch_notifications();
    window.mutator.poll_templates();
    window.settle_filesystem();
    assert!(window
        .mutator
        .templates
        .iter()
        .any(|row| row.name == "Later"));
    assert!(window
        .mutator
        .template_store_error
        .as_ref()
        .unwrap()
        .starts_with("One saved template could not be read."));
    assert_eq!(
        fs::read(misplaced).unwrap(),
        br#"{"schema":1,"name":"Recovered","text":"kept message"}"#
    );
}

#[test]
fn a_directory_catalog_failure_preserves_the_windows_last_rows() {
    seeddesk_test_seal::seal_test!();
    let (mut window, _) = open_chooser();
    window.mutator.template_dialog = None;
    let directory = window
        .mutator
        .chat_store
        .shared_state_directory
        .join(crate::templates::CHAT_TEMPLATE_DIRECTORY_NAME);
    let kept = directory.with_extension("fixture-kept");
    fs::rename(&directory, &kept).unwrap();
    seeddesk_atomic_file::write(&directory, b"unreadable directory").unwrap();
    window.mutator.template_store_retry = true;
    window.mutator.next_template_poll = seeddesk_core::clock::behaviour();
    window.mutator.poll_templates();
    window.settle_filesystem();
    assert_eq!(window.mutator.templates.len(), 2);
    assert!(window
        .mutator
        .template_store_error
        .as_ref()
        .unwrap()
        .contains("Could not refresh"));
    assert!(!window.mutator.template_store_retry);
    let notice = window.mutator.notice.clone();
    window.mutator.notice = None;
    window.advance(CHAT_TEMPLATE_POLL_INTERVAL);
    window.mutator.poll_templates();
    window.settle_filesystem();
    assert!(
        window.mutator.notice.is_none(),
        "permanent failure is reported once"
    );
    assert!(notice.is_some());
    fs::remove_file(&directory).unwrap();
    fs::rename(kept, directory).unwrap();
}

#[test]
fn international_template_message_preserves_preedit_source_focus_and_shaped_pointer_affinity() {
    seeddesk_test_seal::seal_test!();
    let (mut window, _) = open_chooser();
    click_message_end(&mut window);
    super::international::exercise_form(&mut window, |m| {
        match m.template_dialog.as_ref().unwrap() {
            TemplateDialog::Choosing {
                message: Some(field),
                ..
            } => &field.editor,
            _ => panic!("template message"),
        }
    });
    let layout = window.mutator.template_message_layout().unwrap();
    let line = window
        .mutator
        .font
        .layout_line(field(&window).editor.text(), crate::hover_card_text_size());
    let hit = line
        .carets
        .iter()
        .map(|stop| (stop.x, line.hit_test(stop.x)))
        .find(|(_, caret)| caret.affinity == seeddesk_ui::text_layout::Affinity::Trailing)
        .unwrap();
    window.click((
        f64::from(layout.left) + f64::from(hit.0),
        f64::from(layout.top + 3),
    ));
    assert_eq!(field(&window).editor.caret_position(), hit.1);
}
