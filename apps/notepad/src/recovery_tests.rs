use super::*;
use crate::remote::{Answer, Read};
use crate::test_support::{
    block_dir_with_file, chose, drain_store, measured, open_app, opened_app, reopen_after_release,
    restore_blocked_dir, typed,
};

fn edit(app: &mut App, text: &str) {
    let tab = app.active_tab_mut().unwrap();
    tab.document.insert(text);
    tab.touched(Instant::now());
}

#[track_caller]
fn save_local_note(app: &mut App, text: &str, name: &str) -> Record {
    edit(app, text);
    let id = app.tabs[0].record.id.clone();
    app.apply_name(&id, name, false).unwrap();
    app.tabs[0].record.clone()
}

fn old_reply(app: &mut App, path: PathBuf, ticket: u64, revision: crate::document::Version) {
    app.remote_answer(Answer::Write {
        path,
        id: app.tabs[0].record.id.clone(),
        ticket,
        revision,
        closing: true,
        result: Ok(DiskSignature::of(b"first", None)),
    });
}

#[test]
fn earlier_worker_save_cannot_undo_later_save_as_or_close_its_tab() {
    for fails in [false, true] {
        let (mut app, scratch) = App::scratch(if fails {
            "ticket-new-fails"
        } else {
            "ticket-new-succeeds"
        });
        edit(&mut app, "first");
        let old_path = scratch.path("earlier.txt");
        let revision = app.tabs[0].document.version();
        let ticket = app.begin_save(0, Some(&old_path)).unwrap();
        assert!(app.command_enabled(Command::SaveAs));
        let new_path = if fails {
            scratch.path("missing/newer.txt")
        } else {
            scratch.path("newer.txt")
        };
        app.write_file(0, &new_path);
        app.finish_saves_for_test();
        old_reply(&mut app, old_path.clone(), ticket, revision);
        // A newer save that failed leaves the tab on the file the earlier
        // one wrote, the newest that holds its text.
        let bound = if fails { &old_path } else { &new_path };
        assert_eq!(app.tabs.len(), 1);
        assert!(matches!(&app.tabs[0].record.backing, Backing::File { path } if path == bound));
        assert_eq!(app.tabs[0].document.is_modified(), fails);
        assert_eq!(app.tabs[0].save_failure.is_some(), fails);
        assert!(app.status_words().text.contains("earlier save finished"));
        if fails {
            assert!(app.status_words().text.contains("cannot save"));
            assert!(app.status_words().text.contains("now uses that file"));
            let layout = measured(&mut app);
            let band = layout.notice.unwrap();
            assert!(band.message.contains("cannot save"));
            // Retry tries the destination that failed, never the tab's file.
            assert!(band
                .buttons
                .iter()
                .any(|b| b.label == "Retry" && b.control == Control::RetryFailedSave));
        } else {
            app.tabs[0].disk_change = Some(DiskChange {
                kind: DiskKind::Changed,
                message: "The newer file changed again".into(),
                reloadable: true,
                signature: None,
            });
            let layout = measured(&mut app);
            let band = layout.notice.unwrap();
            assert!(band.message.contains("changed again"));
            assert!(band.message.contains("earlier save finished"));
            assert!(band
                .buttons
                .iter()
                .any(|b| b.control == Control::ReloadFromDisk));
        }
        let restored = reopen_after_release(app, &scratch);
        assert!(
            matches!(&restored.tabs[0].record.backing, Backing::File { path } if path == bound)
        );
    }
}

#[test]
fn late_worker_failure_does_not_dirty_a_newer_successful_save() {
    let (mut app, scratch) = App::scratch("ticket-old-fails");
    edit(&mut app, "first");
    let old = scratch.path("earlier.txt");
    let ticket = app.begin_save(0, Some(&old)).unwrap();
    let revision = app.tabs[0].document.version();
    let new = scratch.path("newer.txt");
    app.write_file(0, &new);
    app.finish_saves_for_test();
    app.remote_answer(Answer::Write {
        path: old,
        id: app.tabs[0].record.id.clone(),
        ticket,
        revision,
        closing: false,
        result: Err("server unavailable".into()),
    });
    assert!(!app.tabs[0].document.is_modified());
    assert!(matches!(&app.tabs[0].record.backing, Backing::File { path } if path == &new));
}

#[test]
fn save_tickets_are_app_wide() {
    let (mut app, _scratch) = App::scratch("global-save-tickets");
    let one = app.begin_save(0, None).unwrap();
    app.new_local_tab();
    let two = app.begin_save(1, None).unwrap();
    assert!(two > one);
}

#[test]
fn failed_final_copy_refuses_close_keeps_the_edit_and_retries_on_close() {
    let (mut app, _scratch) = App::scratch("whole-window-failed-copy");
    edit(&mut app, "keep this edit");
    app.store.content_failure = Some("disk full".into());
    assert!(!app.request_close());
    assert_eq!(app.tabs[0].document.text(), "keep this edit");
    assert!(app.status_words().text.contains("disk full"));
    assert!(app.status_words().text.contains("close again"));
    assert!(app.modal.is_none());
    app.store.content_failure = None;
    assert!(app.request_close());
    assert_eq!(
        app.store
            .read_content(&app.tabs[0].record.id)
            .unwrap()
            .as_deref(),
        Some("keep this edit")
    );
}

#[test]
fn worker_open_has_a_recovery_copy_before_any_edit_or_tick() {
    let (mut app, scratch) = App::scratch("worker-open-copy");
    let path = scratch.path("remote.txt");
    app.remote_opens
        .insert(path.clone(), Some(app.focus_intent));
    app.remote_answer(Answer::Read {
        path: path.clone(),
        intent: Read::Open,
        result: Ok((
            "opened text".into(),
            DiskSignature::of(b"opened text", None),
        )),
    });
    let tab = app.active_tab().unwrap();
    assert_eq!(
        app.store.read_content(&tab.record.id).unwrap().as_deref(),
        Some("opened text")
    );
    assert!(tab.recorded);
    assert_eq!(app.tabs.len(), 2);
}

#[test]
fn failed_open_copy_still_shows_the_file_but_never_records_or_restores_it() {
    let (mut app, scratch) = App::scratch("unprotected-worker-open");
    app.store.content_failure = Some("store full".into());
    app.remote_opens
        .insert(scratch.path("remote.txt"), Some(app.focus_intent));
    app.remote_answer(Answer::Read {
        path: scratch.path("remote.txt"),
        intent: Read::Open,
        result: Ok((
            "visible text".into(),
            DiskSignature::of(b"visible text", None),
        )),
    });
    assert_eq!(app.active_tab().unwrap().document.text(), "visible text");
    assert!(!app.active_tab().unwrap().recorded);
    assert!(app
        .active_tab()
        .unwrap()
        .recovery_notice
        .as_ref()
        .unwrap()
        .contains("not protected against a crash"));
    assert!(app
        .status_words()
        .text
        .contains("not protected against a crash"));
    let restored = reopen_after_release(app, &scratch);
    assert_eq!(restored.tabs.len(), 1);
}

#[test]
fn missing_worker_draft_is_loading_and_only_unchanged_disk_text_fills_it() {
    for modified in [false, true] {
        let (mut app, scratch) = App::scratch(if modified {
            "missing-edited-draft"
        } else {
            "missing-clean-draft"
        });
        let path = PathBuf::from("relative-worker.txt");
        let (mut record, _) = app
            .store
            .open_file(
                &path,
                DiskSignature::of(b"original", None),
                LineEnding::Lf,
                Default::default(),
                "original",
            )
            .unwrap();
        record.modified = modified;
        app.store.update(&record).unwrap();
        std::fs::remove_file(scratch.content_path(&record.id)).unwrap();
        let (tab, warning) = app.load_tab_now(record.clone());
        assert_eq!(tab.content_state, ContentState::Loading);
        assert_eq!(warning.is_some(), modified);
        app.tabs.push(tab);
        app.remote_answer(Answer::Read {
            path,
            intent: Read::Poll { id: record.id },
            result: Ok(("original".into(), DiskSignature::of(b"original", None))),
        });
        let tab = app.tabs.last().unwrap();
        assert_eq!(tab.content_state, ContentState::Ready);
        assert_eq!(tab.document.text(), "original");
        assert_eq!(tab.recovery_notice.is_some(), modified);
    }
    let (mut app, _scratch) = App::scratch("missing-draft-changed-file");
    let mut tab = Tab::new(
        app.tabs[0].record.clone(),
        Document::new("", LineEnding::Lf),
    );
    tab.record.disk = Some(DiskSignature::of(b"original", None));
    tab.content_state = ContentState::Loading;
    fill_missing_tab(
        &mut tab,
        Document::new("changed", LineEnding::Lf),
        DiskSignature::of(b"changed", None),
    );
    assert!(matches!(tab.content_state, ContentState::Unreadable(_)));
    assert!(tab.document.text().is_empty());
    app.tabs[0] = tab;
    assert!(!app.command_enabled(Command::Save));
}

#[test]
fn unreadable_note_has_retry_blocks_editing_and_writing_and_leaves_other_tabs_usable() {
    let (mut app, scratch) = App::scratch("unreadable-note-retry");
    edit(&mut app, "original");
    app.flush(true);
    let record = app.tabs[0].record.clone();
    let path = scratch.content_path(&record.id);
    let kept = scratch.path("retained.txt");
    std::fs::rename(&path, &kept).unwrap();
    std::fs::create_dir(&path).unwrap();
    let (tab, warning) = app.load_tab_now(record);
    assert!(warning
        .unwrap()
        .render()
        .starts_with("Can't read this note:"));
    app.tabs[0] = tab;
    assert!(!app.command_enabled(Command::Save));
    app.paste_for_test("overwrite");
    assert!(app.tabs[0].document.text().is_empty());
    assert!(app.request_close());
    assert!(path.is_dir());
    app.new_local_tab();
    app.paste_for_test("other tab works");
    assert_eq!(app.active_tab().unwrap().document.text(), "other tab works");
    app.select_tab(0);
    std::fs::remove_dir(&path).unwrap();
    std::fs::rename(kept, &path).unwrap();
    app.retry_note();
    assert_eq!(app.tabs[0].content_state, ContentState::Ready);
    assert_eq!(app.tabs[0].document.text(), "original");
}

#[test]
fn damaged_utf8_opens_read_only_and_save_as_new_note_keeps_the_original_bytes() {
    let (mut app, scratch) = App::scratch("damaged-text-copy");
    let record = app.tabs[0].record.clone();
    let path = scratch.content_path(&record.id);
    seeddesk_atomic_file::write(&path, b"hello\xffworld").unwrap();
    app.tabs[0] = app.load_tab_now(record).0;
    assert_eq!(app.tabs[0].content_state, ContentState::Damaged);
    assert_eq!(app.tabs[0].document.text(), "hello\u{fffd}world");
    app.run_command(Command::SelectAll);
    app.run_command(Command::Copy);
    assert!(
        matches!(app.effects.last(), Some(Effect::OfferClipboard(text)) if text == "hello\u{fffd}world")
    );
    app.paste_for_test("overwrite");
    app.flush(true);
    app.save_new_note();
    assert_eq!(std::fs::read(path).unwrap(), b"hello\xffworld");
    assert_eq!(app.tabs.len(), 2);
    assert!(app.active_tab().unwrap().record.backing.survives_close());
    assert_ne!(app.tabs[0].record.id, app.tabs[1].record.id);
    assert_eq!(app.tabs[1].document.text(), "hello\u{fffd}world");
}

#[test]
fn deeply_nested_markdown_links_use_heap_work_and_preserve_surrounding_style() {
    let depth = 40_000;
    let source = format!(
        "before {}**leaf**{} after",
        "[".repeat(depth),
        "](target)".repeat(depth)
    );
    let spans = crate::markdown::inline(&source);
    assert_eq!(
        spans.iter().map(|s| s.text.as_str()).collect::<String>(),
        "before leaf after"
    );
    assert!(spans
        .iter()
        .any(|s| s.text == "leaf" && s.style.bold && s.style.link));
    assert!(!spans.last().unwrap().style.link);
}

fn comparing(name: &str) -> (App, ScratchStore, PathBuf) {
    let (mut app, scratch, path) = opened_app(name, "compared.txt", "old\nleft\n");
    edit(&mut app, "mine ");
    seeddesk_atomic_file::write(&path, "disk\r\nright\r\n").unwrap();
    app.show_differences();
    app.finish_comparison_for_test();
    (app, scratch, path)
}

#[test]
fn comparison_close_and_idle_crash_recovery_restore_both_documents_and_endings() {
    for close in [false, true] {
        let (mut app, scratch, path) = comparing(if close {
            "comparison-close"
        } else {
            "comparison-crash"
        });
        let index = app.active;
        let left = app.tabs[index]
            .comparison
            .as_ref()
            .unwrap()
            .left
            .text()
            .to_owned();
        let baseline = app.tabs[index].record.disk;
        edit(&mut app, "right edits ");
        let right = app.tabs[index].document.text().to_owned();
        if close {
            assert!(app.request_close());
        } else {
            app.tick(Instant::now() + Duration::from_secs(1));
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "disk\r\nright\r\n");
        // No finish/forced flush on the crash path.
        let mut restored = reopen_after_release(app, &scratch);
        let tab = &restored.tabs[index];
        let comparison = tab.comparison.as_ref().unwrap();
        assert_eq!(comparison.left.text(), left);
        assert_eq!(tab.document.text(), right);
        assert_eq!(comparison.left.line_ending(), LineEnding::Lf);
        assert_eq!(tab.document.line_ending(), LineEnding::CrLf);
        assert!(comparison.left.is_modified() && tab.document.is_modified());
        assert_eq!(tab.record.disk, baseline);
        seeddesk_atomic_file::write(&path, "third version\n").unwrap();
        restored.poll_disk(true);
        assert!(restored.tabs[index].disk_change.is_some());
    }
}

#[test]
fn comparison_recovery_keeps_saved_right_sides_and_does_not_rewrite_unchanged_snapshots() {
    use std::os::unix::fs::MetadataExt;
    let (mut app, scratch, path) = comparing("comparison-saved-right");
    edit(&mut app, "right edits ");
    let index = app.active;
    assert!(app.flush(false));
    let snapshot = scratch.path(&format!("comparison/{}.json", app.tabs[index].record.id));
    let before = std::fs::metadata(&snapshot).unwrap().ino();
    assert!(app.flush(false));
    assert_eq!(std::fs::metadata(&snapshot).unwrap().ino(), before);
    app.write_file(index, &path);
    app.finish_saves_for_test();
    assert!(!app.tabs[index].document.is_modified());
    let right = app.tabs[index].document.text().to_owned();
    let signature = app.tabs[index].comparison.as_ref().unwrap().right_disk;
    let restored = reopen_after_release(app, &scratch);
    assert_eq!(restored.tabs[index].document.text(), right);
    assert!(!restored.tabs[index].document.is_modified());
    assert!(restored.tabs[index]
        .comparison
        .as_ref()
        .unwrap()
        .left
        .is_modified());
    assert_eq!(
        restored.tabs[index].comparison.as_ref().unwrap().right_disk,
        signature
    );
}

#[test]
fn a_failed_comparison_snapshot_refuses_close_and_resolution_without_losing_either_side() {
    let (mut app, scratch, _) = comparing("comparison-write-failure");
    edit(&mut app, "right edits ");
    let index = app.active;
    let right = app.tabs[index].document.text().to_owned();
    block_dir_with_file(&scratch, "comparison");
    assert!(!app.request_close());
    app.accept_disk();
    assert!(app.tabs[index].comparison.is_some());
    assert_eq!(app.tabs[index].document.text(), right);
    restore_blocked_dir(&scratch, "comparison");
    assert!(app.request_close());
}

#[test]
fn interrupted_resolution_restores_the_chosen_state_before_legacy_reconciliation() {
    for action in [
        "accept",
        "decline",
        "reload",
        "compare-left",
        "compare-right",
    ] {
        for block_record in [false, true] {
            let (mut app, scratch, path) =
                comparing(&format!("resolution-{action}-{block_record}"));
            edit(&mut app, "right edits ");
            let index = app.active;
            assert!(app.flush(true));
            if block_record {
                tests::block_records(&scratch);
            } else {
                tests::block_content(&scratch);
            }
            match action {
                "accept" => app.accept_disk(),
                "decline" => app.decline_disk(),
                "reload" => app.reload_active(),
                "compare-left" => app.compare_with_left(),
                "compare-right" => app.compare_with_right(),
                _ => unreachable!(),
            }
            app.finish_comparison_for_test();
            let expected = app.tabs[index].document.text().to_owned();
            let comparing = app.tabs[index].comparison.is_some();
            let left = app.tabs[index]
                .comparison
                .as_ref()
                .map(|view| view.left.text().to_owned());
            assert!(app.status_words().is_trouble());
            if block_record {
                tests::restore_records(&scratch);
            } else {
                tests::restore_content(&scratch);
            }
            let mut restored = reopen_after_release(app, &scratch);
            assert_eq!(restored.tabs[index].document.text(), expected, "{action}");
            assert_eq!(
                restored.tabs[index].comparison.is_some(),
                comparing,
                "{action}"
            );
            assert_eq!(
                restored.tabs[index]
                    .comparison
                    .as_ref()
                    .map(|view| view.left.text().to_owned()),
                left
            );
            assert_eq!(std::fs::read_to_string(&path).unwrap(), "disk\r\nright\r\n");
            assert!(restored.request_close());
            assert_eq!(
                restored
                    .store
                    .read_recovery(&restored.tabs[index].record.id)
                    .unwrap()
                    .is_some(),
                comparing
            );
        }
    }
}

#[test]
fn keeping_a_changed_comparison_updates_its_signature_and_unsaved_flag_without_typing() {
    let (mut app, scratch, path) = comparing("comparison-keep-view");
    edit(&mut app, "right edits ");
    let index = app.active;
    assert!(app.flush(true));
    app.write_file(index, &path);
    app.finish_saves_for_test();
    seeddesk_atomic_file::write(&path, "new disk copy\n").unwrap();
    app.poll_disk(true);
    app.keep_comparing();
    let known = app.tabs[index].comparison.as_ref().unwrap().right_disk;
    let restored = reopen_after_release(app, &scratch);
    assert!(restored.tabs[index].document.is_modified());
    assert_eq!(
        restored.tabs[index].comparison.as_ref().unwrap().right_disk,
        known
    );
}

#[test]
fn unreadable_comparison_recovery_reopens_the_legacy_draft_read_only() {
    let (mut app, scratch, _) = comparing("comparison-unreadable-load");
    edit(&mut app, "right edits ");
    assert!(app.flush(true));
    let index = app.active;
    let id = app.tabs[index].record.id.clone();
    let left = app.tabs[index]
        .comparison
        .as_ref()
        .unwrap()
        .left
        .text()
        .to_owned();
    let path = scratch.path(&format!("comparison/{id}.json"));
    seeddesk_atomic_file::write(&path, "{broken").unwrap();
    assert!(!app.request_close());
    let mut restored = reopen_after_release(app, &scratch);
    assert!(matches!(
        restored.tabs[index].content_state,
        ContentState::Unreadable(_)
    ));
    assert_eq!(restored.tabs[index].document.text(), left);
    restored.tabs[index]
        .document
        .insert("ignored by the read-only UI");
    restored.flush(true);
    assert_eq!(std::fs::read_to_string(path).unwrap(), "{broken");
}

#[test]
fn failed_idle_protection_retries_on_its_clock_without_another_edit() {
    let (mut app, scratch) = App::scratch("idle-protection");
    held_store(&mut app);
    let start = Instant::now();
    app.tabs[0].document.insert("crash protected draft");
    app.tabs[0].touched(start);
    app.store.content_failure = Some("disk full".into());
    tick_with_store(&mut app, start + AUTOSAVE_IDLE);
    let first = app.tabs[0].protection_failure.as_ref().unwrap();
    assert_eq!(first.failures, 1);
    assert_eq!(
        first.next_retry,
        start + AUTOSAVE_IDLE + Duration::from_secs(1)
    );
    tick_with_store(&mut app, start + AUTOSAVE_IDLE + Duration::from_millis(999));
    assert_eq!(app.tabs[0].protection_failure.as_ref().unwrap().failures, 1);
    tick_with_store(&mut app, start + AUTOSAVE_IDLE + Duration::from_secs(1));
    assert_eq!(app.tabs[0].protection_failure.as_ref().unwrap().failures, 2);
    app.store.content_failure = None;
    let retry = app.tabs[0].protection_failure.as_ref().unwrap().next_retry;
    app.tabs[0].document.insert(" newer");
    app.tabs[0].touched(retry - Duration::from_millis(100));
    tick_with_store(&mut app, retry);
    assert!(
        app.tabs[0].protection_failure.is_some(),
        "edits retain debounce and backoff"
    );
    tick_with_store(&mut app, retry + AUTOSAVE_IDLE);
    assert!(app.tabs[0].protection_failure.is_none());
    let id = app.tabs[0].record.id.clone();
    let restored = reopen_after_release(app, &scratch);
    assert_eq!(
        restored.tabs[restored.tab_index(&id).unwrap()]
            .document
            .text(),
        "crash protected draft newer"
    );
}

#[test]
fn failed_comparison_protection_retries_and_restores_both_sides_after_a_crash() {
    let (mut app, scratch, _) = comparing("comparison-retry-crash");
    held_store(&mut app);
    let index = app.active;
    let id = app.tabs[index].record.id.clone();
    let left = app.tabs[index]
        .comparison
        .as_ref()
        .unwrap()
        .left
        .text()
        .to_owned();
    let start = Instant::now();
    edit(&mut app, "right retry edits ");
    app.tabs[index].touched(start);
    let right = app.tabs[index].document.text().to_owned();
    block_dir_with_file(&scratch, "comparison");
    tick_with_store(&mut app, start + AUTOSAVE_IDLE);
    let failure = app.tabs[index].protection_failure.as_ref().unwrap();
    assert_eq!(failure.failures, 1);
    let retry = failure.next_retry;
    tick_with_store(&mut app, retry - Duration::from_millis(1));
    assert_eq!(
        app.tabs[index]
            .protection_failure
            .as_ref()
            .unwrap()
            .failures,
        1
    );
    restore_blocked_dir(&scratch, "comparison");
    tick_with_store(&mut app, retry - Duration::from_millis(1));
    assert!(
        app.tabs[index].protection_failure.is_some(),
        "no attempt before the retry time"
    );
    tick_with_store(&mut app, retry);
    assert!(app.tabs[index].protection_failure.is_none());
    let restored = reopen_after_release(app, &scratch);
    let tab = &restored.tabs[restored.tab_index(&id).unwrap()];
    assert_eq!(tab.comparison.as_ref().unwrap().left.text(), left);
    assert_eq!(tab.document.text(), right);
    assert_eq!(
        tab.comparison.as_ref().unwrap().left.line_ending(),
        LineEnding::Lf
    );
    assert_eq!(tab.document.line_ending(), LineEnding::CrLf);
}

#[test]
fn retrying_bookkeeping_does_not_rewrite_the_protected_text() {
    use std::os::unix::fs::MetadataExt;
    let (mut app, scratch) = App::scratch("idle-bookkeeping");
    held_store(&mut app);
    let start = Instant::now();
    app.tabs[0].document.insert("protected");
    app.tabs[0].touched(start);
    super::tests::block_records(&scratch);
    tick_with_store(&mut app, start + AUTOSAVE_IDLE);
    let id = app.tabs[0].record.id.clone();
    let path = scratch.content_path(&id);
    let inode = std::fs::metadata(&path).unwrap().ino();
    super::tests::restore_records(&scratch);
    tick_with_store(&mut app, start + AUTOSAVE_IDLE + Duration::from_secs(1));
    assert!(app.tabs[0].protection_failure.is_none());
    assert_eq!(std::fs::metadata(&path).unwrap().ino(), inode);
    tick_with_store(&mut app, start + Duration::from_secs(90));
    assert_eq!(std::fs::metadata(&path).unwrap().ino(), inode);
}

#[test]
fn save_as_answer_refuses_a_retired_origin_instead_of_saving_the_active_tab() {
    let (mut app, scratch) = App::scratch("chooser-origin");
    edit(&mut app, "origin text");
    let origin = (
        app.tabs[0].record.id.clone(),
        app.tabs[0].document.version().document,
    );
    app.new_local_tab();
    edit(&mut app, "other text");
    app.close_tab_now(0);
    let path = scratch.path("chosen.txt");
    app.settle_origin(true, Some(origin), chose(&path));
    app.finish_saves_for_test();
    assert!(!path.exists());
    assert_eq!(app.active_tab().unwrap().document.text(), "other text");
    assert!(app.status_words().text.contains("closed or was replaced"));
}

#[test]
fn right_save_then_decline_then_receipt_keeps_left_unsaved_and_protected() {
    let (mut app, _scratch, path) = opened_app("comparison-save-identity", "document.txt", b"disk");
    let index = app.active;
    let mut left = Document::new("L", LineEnding::Lf);
    left.insert("left");
    let mut right = Document::new("R", LineEnding::Lf);
    right.insert("right");
    assert_eq!(left.revision(), right.revision());
    app.tabs[index].document = right;
    app.tabs[index].comparison = Some(Comparison::new(left, app.tabs[index].record.disk.unwrap()));
    app.write_file(index, &path);
    app.decline_disk();
    let retained = app.tabs[index].document.text().to_owned();
    app.finish_saves_for_test();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "rightR");
    assert_eq!(app.tabs[index].document.text(), retained);
    assert!(app.tabs[index].document.is_modified());
    app.close_tab(index);
    assert!(matches!(app.modal, Some(Modal::Confirm(_))));
    assert!(app
        .store
        .read_content(&app.tabs[index].record.id)
        .unwrap()
        .is_some());
}

#[test]
fn utf16_open_edit_save_and_recovery_keep_representation() {
    use crate::representation::Encoding;
    for encoding in [Encoding::Utf16Le, Encoding::Utf16Be, Encoding::Utf8Bom] {
        let (mut app, _scratch, path) = opened_app(
            "encoded-save",
            "encoded.txt",
            encoding.encode("α\r\n🙂\r\n"),
        );
        let index = app.active;
        assert_eq!(app.tabs[index].document.encoding(), encoding);
        assert_eq!(app.tabs[index].document.text(), "α\n🙂\n");
        edit(&mut app, "new ");
        app.write_file(index, &path);
        app.finish_saves_for_test();
        assert_eq!(
            std::fs::read(&path).unwrap().as_slice(),
            encoding.encode("new α\r\n🙂\r\n").as_ref()
        );
        app.flush(true);
        assert_eq!(app.tabs[index].record.encoding, encoding);
    }
}

#[test]
fn raw_unix_path_opens_and_recovers_with_exact_bytes() {
    use std::{ffi::OsString, os::unix::ffi::OsStringExt};
    let (mut app, scratch) = App::scratch("raw-file-path");
    let path = scratch
        .root
        .join(OsString::from_vec(b"note-\xff.txt".to_vec()));
    seeddesk_atomic_file::write(&path, b"original").unwrap();
    app.open_path(&path);
    app.finish_open_for_test();
    let index = app.active;
    assert!(
        matches!(&app.tabs[index].record.backing, Backing::File {path: actual} if actual == &path)
    );
    edit(&mut app, "retained ");
    assert!(app.flush(true));
    let id = app.tabs[index].record.id.clone();
    let restored = reopen_after_release(app, &scratch);
    let tab = restored
        .tabs
        .iter()
        .find(|tab| tab.record.id == id)
        .unwrap();
    assert!(matches!(&tab.record.backing, Backing::File {path: actual} if actual == &path));
    assert_eq!(tab.document.text(), "retained original");
    assert!(tab.document.is_modified());
}

#[test]
fn comparison_read_completion_is_fenced_by_document_path_save_and_cancellation() {
    for action in ["edit", "replace", "path", "save", "cancel"] {
        let (mut app, scratch, _path) =
            opened_app(&format!("comparison-fence-{action}"), "file.txt", b"disk");
        edit(&mut app, "mine ");
        app.show_differences();
        assert!(app.comparison_pending());
        let index = app.active;
        match action {
            "edit" => edit(&mut app, "new "),
            "replace" => {
                app.tabs[index].document = Document::new("independent", LineEnding::Lf);
            }
            "path" => {
                app.tabs[index].record.backing = Backing::File {
                    path: scratch.path("other.txt"),
                };
            }
            "save" => {
                app.begin_save(index, None).unwrap();
            }
            "cancel" => {
                app.cancel_comparison_read();
                assert!(!app.comparison_pending());
            }
            _ => unreachable!(),
        }
        let expected = app.tabs[index].document.text().to_owned();
        app.finish_comparison_for_test();
        assert!(app.tabs[index].comparison.is_none());
        assert_eq!(app.tabs[index].document.text(), expected);
    }
}

#[test]
fn comparison_failure_and_refresh_decline_keep_both_owned_versions() {
    let (mut app, scratch, path) = comparing("comparison-refresh-fences");
    let index = app.active;
    let left = app.tabs[index]
        .comparison
        .as_ref()
        .unwrap()
        .left
        .text()
        .to_owned();
    let right = app.tabs[index].document.text().to_owned();
    seeddesk_atomic_file::write(&path, b"later disk").unwrap();
    app.compare_with_left();
    app.decline_disk();
    app.finish_comparison_for_test();
    assert_eq!(app.tabs[index].document.text(), left);
    assert!(app.tabs[index].document.is_modified());
    assert!(app.tabs[index].comparison.is_none());
    // Failed reads never replace the retained editable draft.
    std::fs::remove_file(&path).unwrap();
    app.show_differences();
    app.finish_comparison_for_test();
    assert_eq!(app.tabs[index].document.text(), left);
    assert!(app.status_words().is_trouble());
    assert_ne!(left, right);
    assert!(app.flush(true));
    drop(scratch);
}

#[test]
fn reference_copy_uses_only_the_selected_immutable_source_and_preserves_draft() {
    let (mut app, _scratch, _path) = comparing("reference-copy-source");
    let index = app.active;
    let draft = app.tabs[index].document.text().to_owned();
    let reference = app.tabs[index]
        .comparison
        .as_ref()
        .unwrap()
        .left
        .text()
        .to_owned();
    assert!(app.select_reference(0..4));
    assert_eq!(app.reference_selected_text(), Some("mine"));
    app.run_command(Command::Copy);
    assert_eq!(
        app.effects.pop(),
        Some(Effect::OfferClipboard("mine".into()))
    );
    assert!(!app.command_enabled(Command::Cut));
    assert!(!app.command_enabled(Command::Paste));
    assert!(app.paste_destination().is_none());
    app.key(&typed("ignored"));
    assert_eq!(app.tabs[index].document.text(), draft);
    assert_eq!(
        app.tabs[index].comparison.as_ref().unwrap().left.text(),
        reference
    );
    app.focus_draft();
    assert!(!app.reference_has_focus());
    assert!(app.command_enabled(Command::Paste));
}

#[test]
fn authoring_replace_applies_to_one_version_with_grouped_undo_and_original_carets() {
    let (mut app, _scratch) = App::scratch("authoring-grouped-undo");
    let original = "cat é cat\nlast\n";
    app.tabs[0].document = Document::new(original, LineEnding::Lf);
    app.tabs[0].document.select_range(0..original.len());
    let before = app.tabs[0].document.cursors();
    app.request_authoring(crate::tools::Action::ReplaceAll {
        scope: 0..original.len(),
        query: "cat".into(),
        replacement: "dog".into(),
        options: crate::authoring::MatchOptions {
            match_case: true,
            whole_word: true,
        },
    });
    assert!(app.authoring_pending());
    app.poll_authoring();
    assert_eq!(app.tabs[0].document.text(), "dog é dog\nlast\n");
    assert_eq!(app.authoring_report.as_ref().unwrap().affected, 2);
    assert!(app.tabs[0].document.is_modified());
    app.run_command(Command::Undo);
    assert_eq!(app.tabs[0].document.text(), original);
    assert_eq!(app.tabs[0].document.cursors(), before);
    app.run_command(Command::Redo);
    assert_eq!(app.tabs[0].document.text(), "dog é dog\nlast\n");
}

#[test]
fn authoring_cancellation_edits_and_independent_document_identity_reject_late_plans() {
    for outcome in ["cancel", "edit", "selection", "replacement"] {
        let (mut app, _scratch) = App::scratch(&format!("authoring-stale-{outcome}"));
        app.tabs[0].document = Document::new("cat", LineEnding::Lf);
        app.request_authoring(crate::tools::Action::ReplaceAll {
            scope: 0..3,
            query: "cat".into(),
            replacement: "dog".into(),
            options: Default::default(),
        });
        match outcome {
            "cancel" => app.cancel_authoring(),
            "edit" => edit(&mut app, "new "),
            "selection" => app.tabs[0].document.select_all(),
            "replacement" => app.tabs[0].document = Document::new("different", LineEnding::Lf),
            _ => unreachable!(),
        }
        let expected = app.tabs[0].document.text().to_owned();
        app.poll_authoring();
        assert_eq!(app.tabs[0].document.text(), expected);
        assert!(app.authoring_report.is_none());
        assert!(!app.authoring_pending());
    }
}

#[test]
fn pending_authoring_edit_finishes_before_tab_close_decides_about_its_unsaved_text() {
    let (mut app, _scratch, path) = opened_app("authoring-close-order", "source.txt", "b\na\nb\n");
    let index = app.active;
    app.request_authoring(crate::tools::Action::SortUnique { selection: 0..6 });
    app.close_tab(index);
    assert_eq!(app.tabs.len(), 2);
    assert!(app.modal.is_none());
    app.poll_authoring();
    app.finish_pending_tab_closes();
    assert_eq!(app.tabs[index].document.text(), "a\nb\n");
    assert!(matches!(app.modal, Some(Modal::Confirm(_))));
    assert_eq!(std::fs::read_to_string(path).unwrap(), "b\na\nb\n");
}

#[test]
fn requested_word_measurement_reports_its_scope_without_mutating_the_document() {
    let (mut app, _scratch) = App::scratch("authoring-word-measure");
    app.tabs[0].document = Document::new("one-two  猫\n...", LineEnding::Lf);
    let version = app.tabs[0].document.version();
    app.request_authoring(crate::tools::Action::WordCount {
        scope: 0.."one-two  猫".len(),
    });
    app.poll_authoring();
    let report = app.authoring_report.as_ref().unwrap();
    assert_eq!(report.words, Some(2));
    assert_eq!(report.scope, 0.."one-two  猫".len());
    assert_eq!(app.tabs[0].document.version(), version);
    assert!(!app.tabs[0].document.is_modified());
}

#[test]
fn multi_selection_indentation_changes_each_touched_line_once_and_undo_restores_carets() {
    let (mut app, _scratch) = App::scratch("authoring-multicaret-indent");
    let original = "a\nb\nc\nd\n";
    app.tabs[0].document = Document::new(original, LineEnding::Lf);
    app.tabs[0]
        .document
        .set_cursors(vec![Cursor::at(0), Cursor::at(2), Cursor::at(6)]);
    let before = app.tabs[0].document.cursors();
    app.request_authoring(crate::tools::Action::IndentSelections {
        selections: vec![0..3, 2..2, 6..6],
        prefix: "  ".into(),
    });
    app.poll_authoring();
    assert_eq!(app.tabs[0].document.text(), "  a\n  b\nc\n  d\n");
    assert_eq!(app.authoring_report.as_ref().unwrap().affected, 3);
    assert_eq!(app.tabs[0].document.cursors().len(), before.len());
    app.run_command(Command::Undo);
    assert_eq!(app.tabs[0].document.text(), original);
    assert_eq!(app.tabs[0].document.cursors(), before);
    app.run_command(Command::Redo);
    app.request_authoring(crate::tools::Action::UnindentSelections {
        selections: vec![0..8, 12..12],
        tab_width: 2,
    });
    app.poll_authoring();
    assert_eq!(app.tabs[0].document.text(), original);
}

#[test]
fn dropped_text_adoption_is_one_edit_and_rechecks_the_exact_live_recipient() {
    for change in [
        "none",
        "edit",
        "selection",
        "replacement",
        "hidden",
        "closed",
    ] {
        let (mut app, _scratch) = App::scratch(&format!("drop-recipient-{change}"));
        app.tabs[0].document = Document::new("start", LineEnding::Lf);
        let layout = measured(&mut app);
        let x = f64::from(layout.text.x + 1);
        let y = f64::from(layout.text.y + 1);
        assert!(app.admit_text_drop(&layout, x, y));
        let before = app.tabs[0].document.text().to_owned();
        let cursors = app.tabs[0].document.cursors();
        match change {
            "edit" => edit(&mut app, "new "),
            "selection" => app.tabs[0].document.select_all(),
            "replacement" => app.tabs[0].document = Document::new("independent", LineEnding::Lf),
            "hidden" => app.new_local_tab(),
            "closed" => {
                app.tabs.clear();
            }
            _ => (),
        }
        let expected = app.active_tab().map(|tab| tab.document.text().to_owned());
        assert_eq!(app.finish_text_drop("DROP\r\n"), change == "none");
        if change == "none" {
            assert!(app.tabs[0].document.text().contains("DROP\n"));
            app.run_command(Command::Undo);
            assert_eq!(app.tabs[0].document.text(), before);
            assert_eq!(app.tabs[0].document.cursors(), cursors);
        } else {
            assert_eq!(
                app.active_tab().map(|tab| tab.document.text().to_owned()),
                expected
            );
        }
        assert!(!app.finish_text_drop("again"));
    }
}

#[test]
fn admitted_authoring_mutation_survives_later_readonly_or_edit_requests_and_close() {
    for later_edit in [false, true] {
        let (mut app, _scratch, path) =
            opened_app("authoring-admission-order", "source.txt", "cat");
        let index = app.active;
        app.request_authoring(crate::tools::Action::ReplaceAll {
            scope: 0..3,
            query: "cat".into(),
            replacement: "dog".into(),
            options: Default::default(),
        });
        let ticket = app.tabs[index].authoring_request;
        app.request_authoring(if later_edit {
            crate::tools::Action::IndentSelections {
                selections: std::iter::once(0..3).collect(),
                prefix: "  ".into(),
            }
        } else {
            crate::tools::Action::WordCount { scope: 0..3 }
        });
        assert_eq!(app.tabs[index].authoring_request, ticket);
        app.close_tab(index);
        assert!(app.modal.is_none());
        app.poll_authoring();
        app.finish_pending_tab_closes();
        assert_eq!(app.tabs[index].document.text(), "dog");
        let report = app.authoring_report.as_ref().unwrap();
        assert_eq!(report.affected, 1);
        assert_eq!(report.words, None);
        assert!(matches!(app.modal, Some(Modal::Confirm(_))));
        assert_eq!(std::fs::read_to_string(path).unwrap(), "cat");
    }
}

#[test]
fn grouped_external_character_does_not_join_previous_or_following_typing() {
    let mut document = Document::new("", LineEnding::Lf);
    document.insert("a");
    document.insert_grouped("X");
    document.insert("b");
    assert!(document.undo());
    assert_eq!(document.text(), "aX");
    assert!(document.undo());
    assert_eq!(document.text(), "a");
    assert!(document.undo());
    assert_eq!(document.text(), "");
}

#[test]
fn saved_local_deletion_requires_current_confirmation_and_freezes_only_its_target() {
    let (mut app, _scratch) = App::scratch("delete-local-confirmed");
    let record = save_local_note(&mut app, "saved local text", "Shopping");
    assert!(app.request_local_note_deletion(&record));
    assert!(app.local_note_deletion_pending());
    assert!(app.local_note_deletion_confirmation().is_none());
    app.poll_local_note_deletion();
    assert_eq!(app.local_note_deletion_confirmation(), Some(&record));
    assert!(app.confirm_local_note_deletion());
    assert!(app.local_note_deletion_blocks(&record.id));
    app.key(&typed("blocked"));
    assert_eq!(app.tabs[0].document.text(), "saved local text");
    assert!(!app.command_enabled(Command::SaveAs));
    app.new_local_tab();
    edit(&mut app, "independent");
    let other = app.active_tab().unwrap().record.id.clone();
    assert!(!app.local_note_deletion_blocks(&other));
    assert!(app.flush(true));
    assert_eq!(
        app.store.read_content(&record.id).unwrap(),
        None,
        "autosave cannot recreate a removed note before its receipt"
    );
    app.close_tab(0);
    assert_eq!(app.tabs.len(), 2);
    app.poll_local_note_deletion();
    app.finish_pending_tab_closes();
    assert!(app.tabs.iter().all(|tab| tab.record.id != record.id));
    assert_eq!(app.active_tab().unwrap().document.text(), "independent");
    assert!(app
        .store
        .library()
        .unwrap()
        .iter()
        .all(|item| item.id != record.id));
}

#[test]
fn saved_local_deletion_cancel_stale_and_failure_keep_the_note_and_failed_close() {
    for change in ["cancel", "edit", "independent", "failure"] {
        let (mut app, _scratch) = App::scratch(&format!("delete-local-{change}"));
        let record = save_local_note(&mut app, "original", "Saved");
        assert!(app.request_local_note_deletion(&record));
        app.poll_local_note_deletion();
        match change {
            "cancel" => {
                assert!(app.cancel_local_note_deletion());
            }
            "edit" => edit(&mut app, "new "),
            "independent" => app.tabs[0].document = Document::new("replacement", LineEnding::Lf),
            "failure" => {
                let mut recovery = app.tabs[0].recovery();
                if let RecoveryState::Ordinary { document } = &mut recovery.view {
                    document.text = "newer recovery".into();
                }
                app.store.write_recovery(&recovery).unwrap();
            }
            _ => unreachable!(),
        }
        let expected = app.tabs[0].document.text().to_owned();
        assert_eq!(app.confirm_local_note_deletion(), change == "failure");
        if change == "failure" {
            app.close_tab(0);
            assert!(!app.request_close());
        }
        app.poll_local_note_deletion();
        app.finish_pending_tab_closes();
        assert_eq!(app.tabs[0].document.text(), expected);
        assert!(app.store.read_content(&record.id).unwrap().is_some());
        assert!(!app.local_note_deletion_pending());
        if change == "failure" {
            assert!(!app.closing_window);
            assert!(app.status_words().is_trouble());
        }
    }
}

#[test]
fn independent_native_apps_keep_the_later_save_when_workers_complete_in_reverse_order() {
    use seeddesk_app_documents::document::save_order::Status;
    for route in [
        "same",
        "file-alias",
        "directory-alias",
        "relative",
        "new-file-alias",
    ] {
        let (mut first, scratch) = App::scratch("native-save-reverse-workers");
        let path = scratch.path("shared.txt");
        seeddesk_atomic_file::write(&path, "original").unwrap();
        let other_path = match route {
            "file-alias" | "new-file-alias" => {
                let alias = scratch.path("alias.txt");
                std::os::unix::fs::symlink(&path, &alias).unwrap();
                alias
            }
            "directory-alias" => {
                let alias = scratch.path("alias-directory");
                std::os::unix::fs::symlink(&scratch.root, &alias).unwrap();
                alias.join("shared.txt")
            }
            "relative" => {
                // Reach the same scratch file without changing process cwd.
                let cwd = std::env::current_dir().unwrap();
                let mut relative = PathBuf::new();
                for _ in cwd.ancestors().skip(1) {
                    relative.push("..");
                }
                relative.push(path.strip_prefix("/").unwrap());
                relative
            }
            _ => path.clone(),
        };
        first.open_path(&path);
        first.finish_open_for_test();
        let mut later = open_app(&scratch.root);
        later.saves.manual = true;
        later.open_path(&other_path);
        later.finish_open_for_test();
        if route == "new-file-alias" {
            std::fs::remove_file(&path).unwrap();
        }
        assert!(matches!(first.save_order.status(), Status::Ready(_)));
        assert!(matches!(later.save_order.status(), Status::Ready(_)));
        first.tabs[first.active].document.select_all();
        edit(&mut first, "earlier text");
        later.tabs[later.active].document.select_all();
        edit(&mut later, "later text");
        first.write_file(first.active, &path);
        later.write_file(later.active, &other_path);
        let earlier = first
            .saves
            .job_for_test(&path)
            .expect("earlier admitted snapshot");
        let newer = later
            .saves
            .job_for_test(&other_path)
            .expect("later admitted snapshot");
        assert!(earlier.owner.is_some() && newer.owner.is_some());
        assert!(
            !earlier.in_place && !newer.in_place,
            "{route} is a native save"
        );
        assert!(
            earlier.intent < newer.intent,
            "GUI order precedes either worker"
        );
        assert_eq!(earlier.ticket, first.tabs[first.active].save_ticket);
        assert_eq!(newer.ticket, later.tabs[later.active].save_ticket);
        assert_eq!(
            earlier.revision,
            first.tabs[first.active].document.version()
        );
        assert_eq!(newer.revision, later.tabs[later.active].document.version());
        // Release the later GUI-admitted save before the earlier worker even
        // resolves/adopts the destination. Both execute the real file writer.
        later.finish_saves_for_test();
        first.finish_saves_for_test();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "later text",
            "{route}"
        );
        assert_eq!(
            std::fs::read_to_string(&other_path).unwrap(),
            "later text",
            "{route}"
        );
        if matches!(route, "file-alias" | "new-file-alias") {
            assert!(std::fs::symlink_metadata(&other_path)
                .unwrap()
                .file_type()
                .is_symlink());
        }
        if route == "directory-alias" {
            assert!(std::fs::symlink_metadata(other_path.parent().unwrap())
                .unwrap()
                .file_type()
                .is_symlink());
        }
        assert_eq!(first.active_tab().unwrap().document.text(), "earlier text");
        assert!(first.active_tab().unwrap().document.is_modified());
        assert_eq!(later.active_tab().unwrap().document.text(), "later text");
        assert!(!later.active_tab().unwrap().document.is_modified());
    }
}

#[test]
fn cancelled_local_deletion_inspection_cannot_present_its_late_failure() {
    let (mut app, scratch) = App::scratch("delete-local-cancel-error");
    let record = save_local_note(&mut app, "retained visible text", "Saved");
    std::fs::remove_file(scratch.content_path(&record.id)).unwrap();
    let before = app.current_notice();
    assert!(app.request_local_note_deletion(&record));
    assert!(app.cancel_local_note_deletion());
    app.poll_local_note_deletion();
    assert_eq!(app.current_notice(), before);
    assert_eq!(app.tabs[0].document.text(), "retained visible text");
    assert!(app.local_note_deletion_confirmation().is_none());
    assert!(!app.local_note_deletion_pending());
}

#[test]
fn file_save_startup_refuses_preparing_or_unavailable_without_replaying_the_request() {
    use seeddesk_app_documents::document::save_order::{Owner, Service};
    for alias in [false, true] {
        let (mut app, scratch) = App::scratch("notepad-save-startup");
        edit(&mut app, "retained draft");
        let destination = scratch.path("chosen.txt");
        let path = if alias {
            let link = scratch.path("chosen-alias.txt");
            std::os::unix::fs::symlink(&destination, &link).unwrap();
            link
        } else {
            destination.clone()
        };
        app.tabs[0].record.backing = Backing::File { path: path.clone() };
        let record = app.tabs[0].record.clone();
        let version = app.tabs[0].document.version();
        let ticket = app.next_save_ticket;
        let (service, script) = Service::script_for_test();
        app.save_order = service;
        let first = script.take_preparation().unwrap();
        app.run_command(Command::Save);
        assert!(!app.saves.busy());
        assert!(!path.exists());
        assert_eq!(app.tabs[0].record, record);
        assert_eq!(app.tabs[0].document.version(), version);
        assert_eq!(app.next_save_ticket, ticket);
        assert!(app.save_preparation_status().is_some());
        first.finish(Err("injected startup failure".into()));
        app.run_command(Command::Save);
        assert!(!app.saves.busy());
        assert!(!path.exists());
        assert_eq!(app.tabs[0].record, record);
        assert_eq!(app.next_save_ticket, ticket);
        let retry = script
            .take_preparation()
            .expect("Save retries failed startup");
        app.run_command(Command::Save);
        assert!(
            script.take_preparation().is_none(),
            "one preparation at a time"
        );
        assert!(!app.saves.busy());
        assert_eq!(app.next_save_ticket, ticket);
        retry.finish(Ok(Owner::open(&scratch.root.join("ready-order")).unwrap()));
        assert!(app.save_preparation_status().is_none());
        app.finish_saves_for_test();
        assert!(!path.exists(), "readiness never replays a refused save");
        app.run_command(Command::Save);
        let queued = app
            .saves
            .job_for_test(&path)
            .expect("fresh deliberate Save");
        assert!(queued.owner.is_some() && !queued.in_place);
        app.finish_saves_for_test();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "retained draft");
        assert_eq!(
            std::fs::read_to_string(&destination).unwrap(),
            "retained draft"
        );
        if alias {
            assert!(std::fs::symlink_metadata(&path)
                .unwrap()
                .file_type()
                .is_symlink());
        }
        assert!(!app.tabs[0].document.is_modified());
    }
}

#[test]
fn closed_saved_note_deletion_retires_its_library_record_without_opening_it() {
    let (mut app, _scratch) = App::scratch("delete-closed-local");
    let id = save_local_note(&mut app, "completed shopping", "Shopping").id;
    app.close_tab(0);
    let selected = app
        .store
        .library()
        .unwrap()
        .into_iter()
        .find(|record| record.id == id)
        .unwrap();
    let active = app.active_tab().unwrap().record.id.clone();
    assert!(!selected.open);
    assert!(app.local_note_deletion_enabled(&selected));
    assert!(app.request_local_note_deletion(&selected));
    app.poll_local_note_deletion();
    assert_eq!(app.local_note_deletion_confirmation(), Some(&selected));
    assert!(app.confirm_local_note_deletion());
    app.poll_local_note_deletion();
    assert!(app
        .store
        .library()
        .unwrap()
        .iter()
        .all(|record| record.id != id));
    assert_eq!(app.store.read_content(&id).unwrap(), None);
    assert_eq!(app.active_tab().unwrap().record.id, active);
}

#[test]
fn clear_recent_command_persists_empty_suggestions_and_keeps_document_bytes() {
    let (mut app, scratch) = App::scratch("clear-recent-business-command");
    let first = scratch.path("one.txt");
    let second = scratch.path("two.txt");
    seeddesk_atomic_file::write(&first, b"one original").unwrap();
    seeddesk_atomic_file::write(&second, b"two original").unwrap();
    let history = scratch.path("recent.json");
    app.recent = Recent::at(&history);
    app.recent.note(&first);
    app.recent.note(&second);
    assert_eq!(app.recent.files().len(), 2);
    app.clear_recent_files();
    assert!(app.recent.files().is_empty());
    assert!(Recent::at(history).files().is_empty());
    assert_eq!(std::fs::read(first).unwrap(), b"one original");
    assert_eq!(std::fs::read(second).unwrap(), b"two original");
}

#[test]
fn requested_spelling_review_is_lazy_and_correction_is_one_exact_undo_edit() {
    use crate::spelling::{Dictionary, ReviewState, SuggestionState};
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    let (mut app, _scratch) = App::scratch("spelling-real-edit");
    let original = "teh cat";
    app.tabs[0].document = Document::new(original, LineEnding::Lf);
    let count = Arc::new(AtomicUsize::new(0));
    let loads = count.clone();
    let dictionary = Arc::new(move || {
        loads.fetch_add(1, Ordering::SeqCst);
        Dictionary::from_text("cat\nthe\n").map(Arc::new)
    }) as crate::spelling::DictionaryProvider;
    assert_eq!(count.load(Ordering::SeqCst), 0);
    let version = app.tabs[0].document.version();
    assert!(app.review_spelling_with(0..original.len(), dictionary));
    app.spelling.finish_for_test(version);
    assert_eq!(count.load(Ordering::SeqCst), 1);
    let ReviewState::Issue(issue) = app.spelling_state() else {
        panic!("a misspelled word is offered")
    };
    let issue = issue.clone();
    assert_eq!(issue.word(), "teh");
    assert_eq!(issue.range(), 0..3);
    assert!(app.spelling_request_suggestions(&issue));
    app.spelling.finish_for_test(version);
    assert!(
        matches!(app.spelling_suggestions(), SuggestionState::Ready(words) if words.iter().any(|word| word == "the"))
    );
    let cursors = app.tabs[0].document.cursors();
    assert!(app.spelling_correct(&issue, "the"));
    assert_eq!(app.tabs[0].document.text(), "the cat");
    assert!(app.tabs[0].document.is_modified());
    let version = app.tabs[0].document.version();
    app.spelling.finish_for_test(version);
    assert!(matches!(app.spelling_state(), ReviewState::Complete));
    app.sync_spelling_panel();
    assert!(matches!(app.spelling_state(), ReviewState::Closed));
    app.run_command(Command::Undo);
    assert_eq!(app.tabs[0].document.text(), original);
    assert_eq!(app.tabs[0].document.cursors(), cursors);
    assert!(!app.spelling_correct(&issue, "the"));
    assert_eq!(
        count.load(Ordering::SeqCst),
        1,
        "neither going on, undo nor a stale correction loads the dictionary again"
    );
}

#[test]
fn spelling_cancellation_content_changes_and_tab_replacement_refuse_old_issue_tokens() {
    use crate::spelling::{Dictionary, ReviewState};
    use std::sync::Arc;
    for change in ["cancel", "edit", "replacement", "tab", "ignore"] {
        let (mut app, _scratch) = App::scratch(&format!("spelling-origin-{change}"));
        app.tabs[0].document = Document::new("teh cat", LineEnding::Lf);
        let version = app.tabs[0].document.version();
        assert!(app.review_spelling_with(
            0..7,
            Arc::new(|| Dictionary::from_text("cat\nthe\n").map(Arc::new))
        ));
        app.spelling.finish_for_test(version);
        let ReviewState::Issue(issue) = app.spelling_state() else {
            panic!("an issue is selected")
        };
        let issue = issue.clone();
        match change {
            "cancel" => app.cancel_spelling(),
            "edit" => edit(&mut app, "new "),
            "replacement" => app.tabs[0].document = Document::new("different", LineEnding::Lf),
            "tab" => app.new_local_tab(),
            "ignore" => {
                assert!(app.spelling_ignore(&issue));
                app.spelling.finish_for_test(version);
                assert!(matches!(app.spelling_state(), ReviewState::Complete));
            }
            _ => unreachable!(),
        }
        let expected = app.active_tab().unwrap().document.text().to_owned();
        app.poll_spelling();
        assert!(!app.spelling_correct(&issue, "the"));
        assert_eq!(app.active_tab().unwrap().document.text(), expected);
    }
}

#[test]
fn spelling_dictionary_failure_and_actual_approved_dictionary_are_explicit_requested_results() {
    use crate::spelling::{DictionaryError, ReviewState, SpellingFailure};
    use std::sync::Arc;
    let (mut app, _scratch) = App::scratch("spelling-provider-errors");
    app.tabs[0].document = Document::new("hello world", LineEnding::Lf);
    let version = app.tabs[0].document.version();
    assert!(app.review_spelling_with(
        0..11,
        Arc::new(|| Err(DictionaryError::InvalidLine { line: 3 }))
    ));
    app.spelling.finish_for_test(version);
    assert!(matches!(
        app.spelling_state(),
        ReviewState::Failed(SpellingFailure::Dictionary(DictionaryError::InvalidLine {
            line: 3
        }))
    ));
    assert!(app.spelling_failure_notice().is_some());
    assert_eq!(app.tabs[0].document.text(), "hello world");
    assert!(app.review_spelling(0..11));
    app.spelling.finish_for_test(version);
    assert!(matches!(app.spelling_state(), ReviewState::Complete));
    assert_eq!(app.tabs[0].document.version(), version);
    assert!(!app.tabs[0].document.is_modified());
}

#[test]
fn configured_russian_ctrl_z_dispatches_undo_while_unmodified_text_stays_russian() {
    use seeddesk_app_widgets::keys::{
        command_keysym,
        test::{xkb, US_RU},
    };
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let keymap = xkb::Keymap::new_from_string(
        &context,
        US_RU.to_owned(),
        xkb::KEYMAP_FORMAT_TEXT_V1,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
    .expect("the pinned US/Russian map compiles without host layout files");
    let mut state = xkb::State::new(&keymap);
    let ctrl = 1 << keymap.mod_get_index(xkb::MOD_NAME_CTRL);
    let code = keymap.key_by_name("UNDO").unwrap();
    state.update_mask(ctrl, 0, 0, 0, 0, 1);
    let active = state.key_get_one_sym(code).raw();
    let text = state.key_get_utf8(code);
    assert_eq!(
        active,
        seeddesk_app_window::shell::Keysym::Cyrillic_ya.raw()
    );
    let held = TextFieldModifiers {
        control: true,
        ..TextFieldModifiers::default()
    };
    let command = command_keysym(&state, code.raw() - 8, active, held);
    assert_eq!(command, seeddesk_app_window::shell::Keysym::z.raw());
    let (mut app, _scratch) = App::scratch("russian-command-undo");
    app.tabs[0].document = Document::new("kept", LineEnding::Lf);
    app.tabs[0].document.place_caret(4, false);
    edit(&mut app, "changed");
    app.key_event(command, Some(&text), held);
    assert_eq!(app.tabs[0].document.text(), "kept");
    state.update_mask(0, 0, 0, 0, 0, 1);
    let active = state.key_get_one_sym(code).raw();
    let text = state.key_get_utf8(code);
    let plain = TextFieldModifiers::default();
    assert_eq!(text, "я");
    app.key_event(
        command_keysym(&state, code.raw() - 8, active, plain),
        Some(&text),
        plain,
    );
    assert_eq!(app.tabs[0].document.text(), "keptя");
}

/// A readable file whose record cannot be stored opens editable and says it
/// is not protected. Retry, or its own pace, protects it once storage works,
/// and the tab then comes back in the next window with its edits.
#[test]
fn a_file_whose_record_cannot_be_stored_opens_unprotected_until_retry_succeeds() {
    let (mut app, scratch) = App::scratch("record-publication-retry");
    let path = scratch.path("plain.txt");
    seeddesk_atomic_file::write(&path, b"original").unwrap();
    app.store.state_failure = Some("records full".into());
    app.open_path(&path);
    app.finish_open_for_test();
    let index = app.active;
    let tab = &app.tabs[index];
    assert!(matches!(&tab.record.backing, Backing::File { path: open } if open == &path));
    assert_eq!(tab.document.text(), "original");
    assert!(!tab.recorded);
    assert!(tab.protection_failure.is_some(), "Retry is offered");
    assert!(app.status_words().text.contains("records full"));

    edit(&mut app, "still editable ");
    app.retry_protection();
    assert!(
        !app.tabs[index].recorded,
        "a failed retry stays unprotected"
    );
    app.store.state_failure = None;
    app.retry_protection();
    let tab = &app.tabs[index];
    assert!(tab.recorded);
    assert!(tab.protection_failure.is_none());
    assert!(tab.recovery_notice.is_none());
    let id = tab.record.id.clone();
    let restored = reopen_after_release(app, &scratch);
    let tab = restored
        .tabs
        .iter()
        .find(|tab| tab.record.id == id)
        .expect("the protected tab comes back");
    assert_eq!(tab.document.text(), "still editable original");
}

/// A local Reload reads its file on a worker. The text replaces the tab only
/// if the tab still holds what it held when Reload was chosen; an edit, a
/// close, another file, a save or Cancel leaves the tab exactly as it is.
#[test]
fn local_reload_reads_off_the_window_and_replaces_only_an_unchanged_tab() {
    for action in ["apply", "edit", "close", "path", "save", "cancel"] {
        let (mut app, scratch, path) =
            opened_app(&format!("reload-fence-{action}"), "file.txt", b"disk");
        edit(&mut app, "mine ");
        seeddesk_atomic_file::write(&path, b"changed on disk").unwrap();
        let index = app.active;
        app.reload_active();
        assert_eq!(app.tabs[index].document.text(), "mine disk");
        assert_eq!(app.pending_read(), Some(crate::app::PendingRead::Reload));
        match action {
            "apply" => {}
            "edit" => edit(&mut app, "more "),
            "close" => app.close_tab_now(index),
            "path" => {
                app.tabs[index].record.backing = Backing::File {
                    path: scratch.path("other.txt"),
                };
            }
            "save" => {
                app.begin_save(index, None).unwrap();
            }
            "cancel" => {
                app.cancel_comparison_read();
                assert!(app.pending_read().is_none());
            }
            _ => unreachable!(),
        }
        let before = app
            .tabs
            .get(index)
            .map(|tab| tab.document.text().to_owned());
        app.poll_comparison_reads();
        match action {
            "apply" => {
                assert_eq!(app.tabs[index].document.text(), "changed on disk");
                assert!(!app.tabs[index].document.is_modified());
            }
            "close" => assert!(app.tabs.iter().all(
                |tab| !matches!(&tab.record.backing, Backing::File { path: open } if open == &path)
            )),
            _ => assert_eq!(
                app.tabs
                    .get(index)
                    .map(|tab| tab.document.text().to_owned()),
                before,
                "{action}"
            ),
        }
        assert!(app.pending_read().is_none());
    }
}

fn in_german(app: &mut App, check: impl FnOnce(&App)) {
    use crate::test_support::with_language;
    use seeddesk_app_services::regional::Language;
    with_language(Language::German, || {
        app.refresh_language();
        check(app);
    });
    with_language(Language::English, || app.refresh_language());
}

/// Ctrl+R over unsaved edits is one step Undo takes back, text, carets, line
/// endings and encoding, and each side of it comes back after a crash.
#[test]
fn reload_over_edits_is_undone_redone_and_protected() {
    use crate::representation::Encoding;
    use seeddesk_app_window::shell::test::{CTRL, CTRL_SHIFT};
    use seeddesk_app_window::shell::Keysym;
    for crash_after in ["reload", "undo", "redo"] {
        let (mut app, scratch, path) = opened_app(
            &format!("reload-undo-{crash_after}"),
            "file.txt",
            "one\ntwo",
        );
        edit(&mut app, "mine ");
        let index = app.active;
        app.tick(Instant::now() + Duration::from_secs(1));
        let disk = Encoding::Utf16Le.encode("disk\r\ntext").into_owned();
        seeddesk_atomic_file::write(&path, &disk).unwrap();
        let mut window = crate::test_support::open_window(app);
        let cursors = window.app.tabs[index].document.cursors();
        window.chord(CTRL, Keysym::r);
        window.with(|notepad, _| notepad.app.finish_comparison_for_test());
        let reloaded = |app: &App| {
            let tab = &app.tabs[index];
            assert_eq!(tab.document.text(), "disk\ntext");
            assert_eq!(tab.document.line_ending(), LineEnding::CrLf);
            assert_eq!(tab.document.encoding(), Encoding::Utf16Le);
            assert!(!tab.document.is_modified() && !tab.needs_attention());
        };
        let edited = |app: &App| {
            let tab = &app.tabs[index];
            assert_eq!(tab.document.text(), "mine one\ntwo");
            assert_eq!(tab.document.line_ending(), LineEnding::Lf);
            assert_eq!(tab.document.encoding(), Encoding::Utf8);
            assert!(tab.document.is_modified() && tab.needs_attention());
        };
        reloaded(&window.app);
        assert_eq!(
            window.app.status_words().text,
            "Reloaded file.txt. Undo restores your previous edits."
        );
        assert!(!window.app.status_words().is_trouble());
        in_german(&mut window.app_mut().app, |app| {
            assert_eq!(
                app.status_words().text,
                "file.txt wurde neu geladen. „Rückgängig“ stellt Ihre vorherigen Änderungen wieder her."
            );
        });
        assert_eq!(window.app.tab_safety(index), Safety::Safe);
        if crash_after != "reload" {
            window.chord(CTRL, Keysym::z);
            edited(&window.app);
            assert_eq!(window.app.tabs[index].document.cursors(), cursors);
        }
        if crash_after == "redo" {
            window.chord(CTRL_SHIFT, Keysym::z);
            reloaded(&window.app);
        }
        window.with(|notepad, _| {
            notepad.app.tick(Instant::now() + Duration::from_secs(1));
            assert_eq!(notepad.app.tab_safety(index), Safety::Safe);
            notepad.app.store.release();
        });
        drop(window);
        let restored = open_app(&scratch.root);
        if crash_after == "undo" {
            edited(&restored);
        } else {
            reloaded(&restored);
        }
    }
}

#[test]
fn reloading_the_same_file_keeps_the_history_and_promises_no_undo() {
    let (mut app, _scratch, path) = opened_app("reload-same", "file.txt", b"disk");
    edit(&mut app, "mine ");
    seeddesk_atomic_file::write(&path, b"mine disk").unwrap();
    let index = app.active;
    let version = app.tabs[index].document.version();
    app.run_command(Command::Reload);
    app.finish_comparison_for_test();
    assert!(!app.tabs[index].document.is_modified());
    assert_eq!(app.tabs[index].document.version(), version);
    assert_eq!(app.status_words().text, "Reloaded file.txt");
    app.run_command(Command::Undo);
    assert_eq!(app.tabs[index].document.text(), "disk");
}

/// Reload leaves a comparison with the file's text; Undo goes back over what
/// was edited beside it to the person's own version and its history.
#[test]
fn reloading_out_of_a_comparison_keeps_both_edited_sides_for_undo() {
    let (mut app, _scratch, path) = comparing("reload-comparison");
    edit(&mut app, "right edits ");
    let index = app.active;
    seeddesk_atomic_file::write(&path, "newest\n").unwrap();
    app.run_command(Command::Reload);
    app.finish_comparison_for_test();
    assert!(app.tabs[index].comparison.is_none());
    assert!(!app.tabs[index].document.is_modified());
    assert!(app.status_words().text.contains("Undo restores"));
    for text in [
        "newest\n",
        "right edits disk\nright\n",
        "mine old\nleft\n",
        "old\nleft\n",
    ] {
        assert_eq!(app.tabs[index].document.text(), text);
        assert_eq!(
            app.tabs[index].document.is_modified(),
            text != "newest\n",
            "{text:?}"
        );
        app.run_command(Command::Undo);
    }
    assert!(!app.command_enabled(Command::Undo));
}

/// Edits too large to keep for Undo are never dropped without asking, and
/// only the answer Reload drops them.
#[test]
fn a_reload_without_room_for_undo_asks_before_it_drops_edits() {
    let text = "one line of text\n".repeat(200_000);
    for (answer, comparing) in [
        (ActionAnswer::Cancel, false),
        (ActionAnswer::Compare, false),
        (ActionAnswer::Proceed, false),
        (ActionAnswer::Proceed, true),
    ] {
        let (mut app, _scratch, path) = opened_app(
            &format!("reload-memory-{answer:?}-{comparing}"),
            "file.txt",
            &text,
        );
        edit(&mut app, "mine ");
        let index = app.active;
        seeddesk_atomic_file::write(&path, b"disk").unwrap();
        if comparing {
            app.show_differences();
            app.finish_comparison_for_test();
        }
        app.free_memory = Some(9 << 20);
        app.run_command(Command::Reload);
        app.finish_comparison_for_test();
        let shown = |app: &App| {
            let tab = &app.tabs[index];
            tab.draft().1.text().to_owned()
        };
        let edited = shown(&app);
        assert!(edited.starts_with("mine "), "nothing is replaced yet");
        let Some(Modal::Action { question, .. }) = &app.modal else {
            panic!("the loss is asked about");
        };
        assert_eq!(question.title(), "Reload and lose your edits?");
        assert!(question.message().contains("your edits to file.txt"));
        let answers: Vec<_> = question
            .choices()
            .iter()
            .map(|choice| (choice.answer, choice.label.to_string()))
            .collect();
        let mut expected = vec![
            (ActionAnswer::Cancel, "Cancel".to_owned()),
            (ActionAnswer::Compare, "Show differences".to_owned()),
            (ActionAnswer::Proceed, "Reload".to_owned()),
        ];
        if comparing {
            expected.remove(1);
        }
        assert_eq!(answers, expected);
        in_german(&mut app, |app| {
            let Some(Modal::Action { question, .. }) = &app.modal else {
                panic!("still asked");
            };
            assert_eq!(question.title(), "Neu laden und Ihre Änderungen verlieren?");
            assert!(question.message().contains("Ihre Änderungen an file.txt"));
            let labels: Vec<_> = question
                .choices()
                .iter()
                .map(|choice| choice.label.clone())
                .collect();
            let mut expected = vec!["Abbrechen", "Unterschiede anzeigen", "Neu laden"];
            if comparing {
                expected.remove(1);
            }
            assert_eq!(labels, expected);
        });

        let Some(Modal::Action { action, .. }) = app.modal.take() else {
            unreachable!()
        };
        app.answer_action(answer, action);
        app.finish_comparison_for_test();
        assert!(app.modal.is_none(), "asked once");
        match answer {
            ActionAnswer::Cancel => {
                assert_eq!(shown(&app), edited);
                assert!(app.tabs[index].document.can_undo());
            }
            ActionAnswer::Compare => {
                assert_eq!(shown(&app), edited);
                // Comparing takes more memory still, and says so.
                let status = app.status_words().text;
                assert!(
                    status.contains("Comparing file.txt needs about"),
                    "{status}"
                );
                app.free_memory = Some(256 << 20);
                app.show_differences();
                app.finish_comparison_for_test();
                assert_eq!(shown(&app), edited);
                assert!(app.tabs[index].comparison.is_some());
            }
            ActionAnswer::Proceed => {
                assert!(app.tabs[index].comparison.is_none());
                assert_eq!(app.tabs[index].document.text(), "disk");
                assert!(!app.tabs[index].document.is_modified());
                assert!(!app.command_enabled(Command::Undo));
                assert_eq!(app.status_words().text, "Reloaded file.txt");
            }
        }
    }
}

/// Agreeing to lose one text says nothing about another: edits made after the
/// answer are asked about again. A text with nothing unsaved never is.
#[test]
fn consent_to_a_reload_covers_only_the_text_it_was_given_for() {
    let text = "one line of text\n".repeat(200_000);
    let (mut app, _scratch, path) = opened_app("reload-consent", "file.txt", &text);
    app.free_memory = Some(9 << 20);
    seeddesk_atomic_file::write(&path, format!("x{text}")).unwrap();
    app.run_command(Command::Reload);
    app.finish_comparison_for_test();
    assert!(app.modal.is_none(), "no unsaved edits to lose");
    let index = app.active;
    assert!(app.tabs[index].document.text().starts_with('x'));

    edit(&mut app, "mine ");
    app.run_command(Command::Reload);
    app.finish_comparison_for_test();
    let Some(Modal::Action { action, .. }) = app.modal.take() else {
        panic!("the loss is asked about");
    };
    edit(&mut app, "more ");
    app.answer_action(ActionAnswer::Proceed, action);
    app.finish_comparison_for_test();
    assert!(app.tabs[index].document.text().starts_with("mine more "));
    assert!(matches!(app.modal, Some(Modal::Action { .. })));
}

/// A store whose commands wait until the test runs each one, as a slow disk
/// or another window holding the store's lock makes them wait.
fn held_store(app: &mut App) {
    app.store.manual_for_test();
}

/// Complete exactly the store work this clock tick admitted, delivering each
/// receipt at the same manual time before observing its retry deadline.
fn tick_with_store(app: &mut App, now: Instant) {
    app.tick(now);
    while app.store.step_for_test() {
        app.poll_store_at(now);
    }
}

fn protections_queued(app: &App) -> usize {
    app.store
        .queued_for_test()
        .into_iter()
        .filter(|command| matches!(command, crate::persistence::Command::Protect(_)))
        .count()
}

/// After the idle pause the protection is only asked for: the window keeps
/// taking edits while the store works, and the tab is protected exactly for
/// the revision that reached the store, no later one.
#[test]
fn idle_protection_waits_off_the_window_and_counts_only_what_reached_the_store() {
    let (mut app, _scratch) = App::scratch("held-idle-protection");
    held_store(&mut app);
    edit(&mut app, "first ");
    let start = Instant::now();
    app.tick(start + AUTOSAVE_IDLE);
    assert_eq!(protections_queued(&app), 1);
    assert_eq!(app.tab_safety(0), Safety::Pending);
    edit(&mut app, "second ");
    assert_eq!(app.tabs[0].document.text(), "first second ");
    assert!(app.store.step_for_test());
    app.store_woke();
    assert_eq!(
        app.tab_safety(0),
        Safety::Stale,
        "the newer edit is not stored yet"
    );
    app.tick(start + AUTOSAVE_IDLE * 3);
    assert_eq!(protections_queued(&app), 1);
    assert!(app.store.step_for_test());
    app.store_woke();
    assert_eq!(app.tab_safety(0), Safety::Safe);
    let id = app.tabs[0].record.id.clone();
    assert_eq!(
        app.store.read_content(&id).unwrap().as_deref(),
        Some("first second ")
    );
}

/// Closing the window waits for the store to have every tab, and closes as
/// soon as it says so; nothing is taken as stored on the way.
#[test]
fn closing_the_window_waits_for_the_store_and_then_closes() {
    let (mut app, _scratch) = App::scratch("held-close");
    held_store(&mut app);
    edit(&mut app, "keep this");
    assert!(!app.request_close());
    assert!(!app.close_ready(), "still waiting for the store");
    drain_store(&mut app);
    assert!(app.close_ready());
    let id = app.tabs[0].record.id.clone();
    assert_eq!(
        app.store.read_content(&id).unwrap().as_deref(),
        Some("keep this")
    );
}

/// A protection that fails keeps the tab and its text, refuses the close
/// with the reason, and protects it once Retry succeeds.
#[test]
fn a_failed_protection_refuses_the_close_until_retry_succeeds() {
    let (mut app, _scratch) = App::scratch("held-failure");
    held_store(&mut app);
    edit(&mut app, "keep this edit");
    app.store.content_failure = Some("disk full".into());
    assert!(!app.request_close());
    drain_store(&mut app);
    assert!(!app.close_ready());
    assert!(!app.request_close());
    assert_eq!(app.tab_safety(0), Safety::Pending);
    drain_store(&mut app);
    assert!(!app.close_ready());
    assert!(app.status_words().text.contains("disk full"));
    assert_eq!(app.tab_safety(0), Safety::Failed);
    assert_eq!(app.tabs[0].document.text(), "keep this edit");
    app.store.content_failure = None;
    app.retry_protection();
    drain_store(&mut app);
    assert_eq!(app.tab_safety(0), Safety::Safe);
    assert!(!app.request_close());
    drain_store(&mut app);
    assert!(app.request_close());
}

/// A saved Notepad file keeps its text when its tab closes, so the close
/// waits until the store has its newest edit.
#[test]
fn closing_a_kept_note_waits_until_its_newest_text_is_stored() {
    let (mut app, _scratch) = App::scratch("held-kept-close");
    edit(&mut app, "Shopping");
    app.run_command(Command::Save);
    let id = app.tabs[0].record.id.clone();
    assert!(app.tabs[0].record.backing.survives_close());
    app.new_local_tab();
    held_store(&mut app);
    app.select_tab(0);
    edit(&mut app, "More ");
    app.close_tab(0);
    assert!(
        app.tab_index(&id).is_some(),
        "the close waits for the store"
    );
    drain_store(&mut app);
    assert!(app.tab_index(&id).is_none());
    while app.store.step_for_test() {}
    assert_eq!(
        app.store.read_content(&id).unwrap().as_deref(),
        Some("ShoppingMore ")
    );
}

#[test]
fn saving_elsewhere_finishes_while_the_store_is_held() {
    let (mut app, scratch) = App::scratch("held-save-elsewhere");
    held_store(&mut app);
    edit(&mut app, "written anyway");
    let path = scratch.path("elsewhere.txt");
    app.write_file(0, &path);
    app.finish_saves_for_test();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "written anyway");
    assert_eq!(protections_queued(&app), 1, "the store is still held");
    assert!(app.tabs[0].save_failure.is_none());
}

#[test]
fn a_comparison_waits_for_its_snapshot_and_is_dropped_if_the_tab_changed() {
    for edited in [false, true] {
        let (mut app, _scratch, path) =
            opened_app(&format!("held-comparison-{edited}"), "file.txt", b"disk");
        edit(&mut app, "mine ");
        seeddesk_atomic_file::write(&path, b"changed").unwrap();
        held_store(&mut app);
        app.show_differences();
        app.poll_comparison_reads();
        let index = app.active;
        assert!(
            app.tabs[index].comparison.is_none(),
            "not before the store has it"
        );
        assert!(app.tabs[index].transition.is_some());
        if edited {
            edit(&mut app, "more ");
        }
        assert!(app.store.step_for_test());
        app.store_woke();
        assert_eq!(app.tabs[index].comparison.is_some(), !edited);
        assert!(app.tabs[index].transition.is_none());
        if edited {
            assert_eq!(app.tabs[index].document.text(), "mine more disk");
            assert_eq!(
                protections_queued(&app),
                1,
                "what is shown is stored instead"
            );
        }
    }
}

/// Files kept in place on a server are overwritten (never replaced); an overtaken earlier save
/// writes nothing and leaves its draft unsaved across path spellings or windows.
#[test]
fn in_place_saves_keep_the_later_save_last_across_spellings_and_windows() {
    use seeddesk_app_documents::document::save_order::{Intent, Owner};
    for other_window in [false, true] {
        let (mut app, scratch) = App::scratch(&format!("in-place-order-{other_window}"));
        std::fs::create_dir_all(scratch.path("sub")).unwrap();
        let path = scratch.path("shared.txt");
        let alias = scratch.path("sub/../shared.txt");
        edit(&mut app, "earlier");
        app.write_remote(0, &path, false);
        if other_window {
            let owner = Owner::open(&scratch.root.join("test-save-order")).unwrap();
            let later = owner.admit_in_place(&alias, Intent::capture()).unwrap();
            let written = later
                .write_in_place(|destination| seeddesk_atomic_file::write(destination, b"later"))
                .unwrap();
            assert!(written.is_some());
        } else {
            app.new_local_tab();
            edit(&mut app, "later");
            let index = app.active;
            app.write_remote(index, &alias, false);
            let answer = app.saves.complete(&alias).unwrap();
            app.remote_answer(answer);
        }
        let answer = app.saves.complete(&path).unwrap();
        app.remote_answer(answer);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "later");
        assert!(
            app.tabs[0].document.is_modified(),
            "the overtaken save left its draft unsaved"
        );
        assert!(app
            .status_words()
            .text
            .contains("A newer save was requested for this file"));
    }
}

/// A file reached through a link may lead onto a server, so its Reload is
/// classified on the read lane's worker, never on the window, and the
/// remote reader reads it whole.
#[test]
fn reloading_a_file_through_a_link_is_classified_off_the_window() {
    let (mut app, scratch) = App::scratch("reload-through-link");
    std::fs::create_dir(scratch.path("real")).unwrap();
    std::os::unix::fs::symlink(scratch.path("real"), scratch.path("link")).unwrap();
    let real = scratch.path("real").join("file.txt");
    let path = scratch.path("link").join("file.txt");
    seeddesk_atomic_file::write(&real, b"first").unwrap();
    app.open_path(&path);
    assert!(app.remote.wait(std::time::Duration::from_secs(30)));
    app.remote_answers(Instant::now());
    let index = app.active;
    assert_eq!(app.tabs[index].document.text(), "first");
    seeddesk_atomic_file::write(&real, b"second").unwrap();
    app.reload_active();
    app.poll_comparison_reads();
    assert_eq!(
        app.tabs[index].document.text(),
        "first",
        "not before it is read"
    );
    assert!(app.remote.wait(std::time::Duration::from_secs(30)));
    app.remote_answers(Instant::now());
    assert_eq!(app.tabs[index].document.text(), "second");
}

#[test]
fn first_file_autosave_restores_its_snapshot_if_interrupted_before_the_record() {
    let (mut app, scratch, _path) = opened_app(
        "first-autosave-interrupted-record",
        "file.txt",
        b"disk text",
    );
    let index = app.active;
    let id = app.tabs[index].record.id.clone();
    held_store(&mut app);
    edit(&mut app, "draft ");
    let expected = app.tabs[index].document.text().to_owned();
    app.flush(false);
    let protection = app
        .store
        .queued_for_test()
        .into_iter()
        .find_map(|command| match command {
            crate::persistence::Command::Protect(protection) if protection.id == id => {
                Some(protection.clone())
            }
            _ => None,
        })
        .expect("the edited file's protection was queued");
    let saved = protection
        .recovery
        .as_ref()
        .expect("an edited file snapshots before its first draft content");
    app.store.write_recovery(saved).unwrap();
    app.store
        .write_content(&id, protection.content.as_deref().unwrap())
        .unwrap();
    // The record write and its completion have not happened.
    let restored = reopen_after_release(app, &scratch);
    let tab = &restored.tabs[restored.tab_index(&id).unwrap()];
    assert_eq!(tab.document.text(), expected);
    assert!(tab.document.is_modified());
}

#[test]
fn autosave_waits_for_a_pending_comparison_snapshot_then_protects_the_current_draft() {
    let (mut app, scratch, _path) = opened_app("comparison-autosave-order", "file.txt", b"disk");
    edit(&mut app, "mine ");
    assert!(app.flush(true));
    let index = app.active;
    let id = app.tabs[index].record.id.clone();
    let persisted = app.store.read_content(&id).unwrap().unwrap().text;
    held_store(&mut app);
    app.finish_show_differences(
        index,
        Document::new("changed on disk", LineEnding::Lf),
        DiskSignature::of(b"changed on disk", None),
    );
    assert!(app.tabs[index].transition.is_some());
    edit(&mut app, "newer ");
    let expected = app.tabs[index].document.text().to_owned();
    app.flush(false);
    assert_eq!(
        protections_queued(&app),
        0,
        "no newer content can outrun the pending snapshot"
    );
    assert_eq!(
        app.store.read_content(&id).unwrap().unwrap().text,
        persisted
    );
    assert!(app.store.step_for_test()); // The older comparison snapshot lands.
    assert_eq!(
        app.store.read_content(&id).unwrap().unwrap().text,
        persisted
    );
    app.store_woke(); // Reject the stale view and queue current protection.
    assert!(app.tabs[index].comparison.is_none());
    assert_eq!(protections_queued(&app), 1);
    assert!(app.store.step_for_test());
    // Test restart before the protection completion is handled.
    let restored = reopen_after_release(app, &scratch);
    let tab = &restored.tabs[restored.tab_index(&id).unwrap()];
    assert_eq!(tab.document.text(), expected);
    assert!(tab.document.is_modified());
}

#[test]
fn discarding_a_recovered_copy_requires_confirmation_and_cancel_keeps_its_bytes() {
    let (mut app, scratch) = App::scratch("recovered-discard-confirmation");
    let mut record = app.tabs[0].record.clone();
    record.recovered = true;
    app.tabs[0].record = record.clone();
    app.store.update(&record).unwrap();
    let path = scratch.content_path(&record.id);
    seeddesk_atomic_file::write(&path, b"private\xffbytes").unwrap();
    app.tabs[0].content_state = ContentState::Damaged;
    app.ask_discard_recovered_copy();
    let Some(Modal::Confirm(question)) = app.modal.take() else {
        panic!("explicit confirmation required");
    };
    assert_eq!(question.question.title(), "Discard this recovered copy?");
    assert_eq!(
        question
            .question
            .choices()
            .iter()
            .map(|choice| choice.answer)
            .collect::<Vec<_>>(),
        [Unsaved::Cancel, Unsaved::Discard]
    );
    app.answer(Unsaved::Cancel, &record.id);
    assert_eq!(std::fs::read(&path).unwrap(), b"private\xffbytes");
    assert!(app.tab_index(&record.id).is_some());
    app.ask_discard_recovered_copy();
    let Some(Modal::Confirm(question)) = app.modal.take() else {
        panic!("confirmation again");
    };
    app.answer(Unsaved::Discard, &question.target);
    app.poll_store();
    assert!(app.tab_index(&record.id).is_none());
    assert!(!path.exists());
}
