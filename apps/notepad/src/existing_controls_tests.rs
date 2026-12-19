//! Deterministic existing-control fixtures. These are run by the parent's gate.
use super::*;
use crate::font::Fonts;
use crate::test_support::{
    click_rect as click, comparing_app, count_pixels, measure, named, opened_app, paint_measured,
    shifted, typed,
};
use seeddesk_ui::text_layout::Affinity;

fn measured(app: &mut App, scale: i32) -> (Layout, Fonts) {
    measure(app, 960 * scale, 680 * scale, scale)
}

fn comparing(name: &str) -> (App, ScratchStore) {
    let (mut app, scratch, _) = comparing_app(
        name,
        "comparison.txt",
        "same\nremoved\n\tGrüße שלום words\nlast",
        "same\n\tGrüße שלום words\ninserted\nlast",
    );
    app.focused = true;
    (app, scratch)
}

fn saved(name: &str) -> (App, ScratchStore, String) {
    let (mut app, scratch) = App::scratch(name);
    app.active_tab_mut()
        .unwrap()
        .document
        .insert("retained text");
    let id = app.active_tab().unwrap().record.id.clone();
    app.apply_name(&id, "Shopping", false).unwrap();
    (app, scratch, id)
}

fn prepare_delete_confirmation(app: &mut App) {
    app.run_command(Command::DeleteLocalNote);
    app.poll_local_note_deletion();
    app.present_local_note_deletion_confirmation();
}

#[test]
fn reference_pointer_selects_utf8_and_copies_without_changing_either_document() {
    for scale in [1, 2] {
        let (mut app, _scratch) = comparing(&format!("reference-controls-{scale}"));
        let (_layout, _fonts) = measured(&mut app, scale);
        let reference = app.active_tab().unwrap().comparison.as_ref().unwrap();
        let index = reference
            .rows()
            .iter()
            .position(|row| row.left == Some(2))
            .unwrap();
        let start = reference.left.line_start(2) + 1; // After the tab.
        let end = start + "Grüße".len();
        let before_left = reference.left.text().to_owned();
        let before_right = app.active_tab().unwrap().document.text().to_owned();
        app.scroll_row = ScrollView::at(index.saturating_sub(1));
        app.scroll_column = ScrollView::at(1);
        let (layout, mut fonts) = measured(&mut app, scale);
        let row = view::reference_row(&app, &layout, index).unwrap();
        let x1 = f64::from(row.caret_x(start, Affinity::Leading));
        let x2 = f64::from(row.caret_x(end, Affinity::Leading));
        let y = f64::from(row.y + layout.line_height / 2);
        assert_eq!(view::control_at(&layout, x1, y), Some(Control::Reference));
        assert_eq!(view::reference_offset_at(&app, &layout, x1, y), Some(start));
        app.pointer_moved(&layout, x1, y);
        app.pointer_pressed(&layout, 100, false);
        app.pointer_moved(&layout, x2, y);
        app.pointer_released(&layout);
        assert!(app.reference_has_focus());
        assert_eq!(app.reference_selected_text(), Some("Grüße"));
        let mut bytes = paint_measured(&app, &layout, &mut fonts);
        let canvas =
            seeddesk_app_drawing::canvas::Canvas::new(&mut bytes, app.width, app.height, 1);
        let area = layout.comparison.unwrap().left_text;
        assert!(
            count_pixels(&canvas, area, |p| p
                == seeddesk_app_widgets::theme::field_selection())
                > 0
        );
        app.run_command(Command::Copy);
        assert_eq!(
            app.effects.last(),
            Some(&Effect::OfferClipboard("Grüße".into()))
        );
        for command in [
            Command::Cut,
            Command::Paste,
            Command::Undo,
            Command::Redo,
            Command::IndentLines,
        ] {
            assert!(!app.command_enabled(command));
        }
        app.key(&typed("must not edit"));
        assert_eq!(
            app.active_tab()
                .unwrap()
                .comparison
                .as_ref()
                .unwrap()
                .left
                .text(),
            before_left
        );
        assert_eq!(app.active_tab().unwrap().document.text(), before_right);
        let node = crate::inspect::payload(&app, &layout, x1, y).unwrap();
        assert!(node
            .nodes
            .iter()
            .any(|node| node.role == "text-area" && node.interactive));
        let draft = layout.text;
        click(&mut app, &layout, draft);
        assert!(!app.reference_has_focus());
    }
}

#[test]
fn reference_focus_commands_and_backwards_drag_keep_the_reference_anchor() {
    let (mut app, _scratch) = comparing("reference-focus-controls");
    let (layout, _fonts) = measured(&mut app, 1);
    let f6 = named(Key::F6);
    assert_eq!(
        app.command_table().matching_press(&f6).unwrap().action,
        Command::FocusReference
    );
    app.key(&f6);
    assert!(app.reference_has_focus());
    let reference = app.active_tab().unwrap().comparison.as_ref().unwrap();
    let start = reference.left.line_start(2) + 1;
    let end = start + "Grüße".len();
    app.select_reference_to(end, start);
    assert_eq!(
        app.active_tab()
            .unwrap()
            .comparison
            .as_ref()
            .unwrap()
            .left
            .selection_anchor(),
        end
    );
    app.move_reference_caret(Motion::Right, true);
    assert!(app
        .active_tab()
        .unwrap()
        .comparison
        .as_ref()
        .unwrap()
        .left
        .text()
        .is_char_boundary(
            app.active_tab()
                .unwrap()
                .comparison
                .as_ref()
                .unwrap()
                .left
                .caret()
        ));
    app.reveal_reference_shaped(&layout);
    app.key(&shifted(Key::F6));
    assert!(!app.reference_has_focus());
}

#[test]
fn comparison_pending_has_cancel_and_cancelled_answer_has_no_authority() {
    let (mut app, _scratch, path) =
        opened_app("comparison-pending-controls", "read.txt", "original");
    seeddesk_atomic_file::write(&path, "changed").unwrap();
    app.show_differences();
    assert!(app.comparison_pending());
    let (layout, _fonts) = measured(&mut app, 1);
    let band = layout.notice.as_ref().unwrap();
    assert!(band.message.contains("Reading the file"));
    let cancel = band
        .buttons
        .iter()
        .find(|button| button.control == Control::Command(Command::CancelComparison))
        .unwrap()
        .rect;
    click(&mut app, &layout, cancel);
    assert!(!app.comparison_pending());
    app.finish_comparison_for_test();
    assert!(app.active_tab().unwrap().comparison.is_none());
    assert_eq!(app.active_tab().unwrap().document.text(), "original");
}

#[test]
fn remote_file_change_offers_the_existing_comparison_actions() {
    let (mut app, _scratch) = App::scratch("remote-comparison-controls");
    // Relative paths classify as remote without touching network storage.
    assert!(crate::remote::is_remote(Path::new("remote.txt")));
    app.active_tab_mut().unwrap().record.backing = Backing::File {
        path: "remote.txt".into(),
    };
    app.active_tab_mut().unwrap().disk_change = Some(DiskChange {
        kind: DiskKind::Changed,
        reloadable: true,
        signature: None,
        message: crate::messages::notice("The file changed on disk.", &[]),
    });
    let (layout, _fonts) = measured(&mut app, 1);
    assert!(layout
        .notice
        .as_ref()
        .unwrap()
        .buttons
        .iter()
        .any(|button| button.control == Control::ShowDifferences));
    assert!(app.command_enabled(Command::ShowDifferences));
    app.active_tab_mut().unwrap().comparison = Some(Comparison::new(
        Document::new("reference", LineEnding::Lf),
        DiskSignature::of(b"draft", None),
    ));
    assert!(app.command_enabled(Command::CompareWithLeft));
    assert!(app.command_enabled(Command::CompareWithRight));
}

#[test]
fn clear_recent_suggestions_keeps_the_saved_note_and_file_bytes() {
    let (mut app, scratch, id) = saved("clear-recent-controls");
    // The library lists closed notes; a saved note in an open tab is absent.
    app.close_tab(app.active);
    assert!(app
        .store
        .library()
        .unwrap()
        .iter()
        .any(|record| record.id == id));
    let retained = app.store.read_content(&id).unwrap().unwrap().text;
    assert_eq!(retained, "retained text");
    let path = scratch.path("keep.txt");
    seeddesk_atomic_file::write(&path, "keep file").unwrap();
    app.recent = Recent::at(scratch.path("recent.json"));
    app.recent.note(&path);
    assert!(!app.recent.files().is_empty());
    app.run_command(Command::ClearRecentFiles);
    assert!(app.recent.files().is_empty());
    assert_eq!(std::fs::read_to_string(path).unwrap(), "keep file");
    assert!(app
        .store
        .library()
        .unwrap()
        .iter()
        .any(|record| record.id == id));
    assert_eq!(app.store.read_content(&id).unwrap().unwrap().text, retained);
}

#[test]
fn delete_confirmation_defaults_to_cancel_and_an_old_ticket_cannot_answer_a_new_one() {
    let (mut app, _scratch, id) = saved("delete-ticket-controls");
    app.run_command(Command::DeleteLocalNote);
    assert!(app
        .local_note_deletion_words()
        .unwrap()
        .contains("Preparing"));
    assert!(app.command_enabled(Command::CancelLocalNoteDeletion));
    app.poll_local_note_deletion();
    app.present_local_note_deletion_confirmation();
    let Some(Modal::Confirm(old)) = app.modal.take() else {
        panic!("prepared confirmation");
    };
    assert!(old.question.title().contains("Shopping"));
    assert_eq!(
        old.question.choices()[old.question.focused()].answer,
        Unsaved::Cancel
    );
    app.answer_confirmation(Unsaved::Cancel, &old.target, old.deleting_local_note);
    assert!(app.store.read_content(&id).unwrap().is_some());
    app.run_command(Command::DeleteLocalNote);
    app.poll_local_note_deletion();
    let new_ticket = app.local_note_deletion_confirmation_ticket();
    assert_ne!(new_ticket, old.deleting_local_note);
    app.answer_confirmation(Unsaved::Discard, &old.target, old.deleting_local_note);
    app.answer_confirmation(Unsaved::Cancel, &old.target, old.deleting_local_note);
    assert_eq!(app.local_note_deletion_confirmation_ticket(), new_ticket);
    assert!(!app.local_note_deletion_is_deleting());
}

#[test]
fn delete_button_closes_only_the_confirmed_note_and_leaves_other_notes_usable() {
    let (mut app, _scratch, id) = saved("delete-button-controls");
    prepare_delete_confirmation(&mut app);
    let (layout, _fonts) = measured(&mut app, 1);
    let Some(view::PanelLayout::Confirm(panel)) = layout.modal.as_ref().map(|modal| &modal.inner)
    else {
        panic!("delete panel");
    };
    let delete = panel
        .answers
        .iter()
        .find(|(answer, _, _)| *answer == Unsaved::Discard)
        .unwrap()
        .1;
    click(&mut app, &layout, delete);
    assert!(app.local_note_deletion_is_deleting());
    assert!(!app.command_enabled(Command::CancelLocalNoteDeletion));
    assert!(app
        .local_note_deletion_words()
        .unwrap()
        .contains("Deleting"));
    assert!(!app.command_enabled(Command::SaveAs));
    app.new_local_tab();
    app.active_tab_mut().unwrap().document.insert("independent");
    assert!(app.command_enabled(Command::SaveAs));
    assert!(app.flush(true));
    assert!(app.store.read_content(&id).unwrap().is_none());
    app.poll_local_note_deletion();
    assert!(app.tabs.iter().all(|tab| tab.record.id != id));
    assert_eq!(app.active_tab().unwrap().document.text(), "independent");
    assert!(app
        .store
        .library()
        .unwrap()
        .iter()
        .all(|record| record.id != id));
}

#[test]
fn deletion_failure_keeps_the_note_and_reports_through_the_existing_notice() {
    let (mut app, _scratch, id) = saved("delete-failure-controls");
    prepare_delete_confirmation(&mut app);
    let Some(Modal::Confirm(confirm)) = app.modal.take() else {
        panic!("delete panel");
    };
    // A newer stored recovery invalidates the prepared exact-content token.
    let mut recovery = app.active_tab().unwrap().recovery();
    if let RecoveryState::Ordinary { document } = &mut recovery.view {
        document.text = "newer retained work".into();
    }
    app.store.write_recovery(&recovery).unwrap();
    app.answer_confirmation(
        Unsaved::Discard,
        &confirm.target,
        confirm.deleting_local_note,
    );
    app.poll_local_note_deletion();
    assert!(app.tabs.iter().any(|tab| tab.record.id == id));
    assert_eq!(app.active_tab().unwrap().document.text(), "retained text");
    assert!(app.store.read_content(&id).unwrap().is_some());
    assert!(app.status_words().is_trouble());
}
