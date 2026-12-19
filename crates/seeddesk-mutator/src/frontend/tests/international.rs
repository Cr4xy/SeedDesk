use super::*;
use crate::frontend::headless::HeadlessMutator;
use seeddesk_ui::{
    composition::{Preedit, Target, Transaction, Update},
    text_layout::{Affinity, Caret},
};

fn composer() -> (HeadlessMutator, usize) {
    let mut window = HeadlessMutator::open();
    let index = window.store_chat("79797979797979797979797979797979");
    window.mutator.select_chat(index);
    window.focus();
    (window, index)
}
fn preedit_cursor(text: &str, cursor_begin: i32, cursor_end: i32) -> Update {
    Update {
        preedit: Some(Preedit {
            text: text.into(),
            cursor_begin,
            cursor_end,
        }),
        ..Default::default()
    }
}
fn preedit(text: &str) -> Update {
    preedit_cursor(text, 0, text.len() as i32)
}
fn commit_update(text: &str) -> Update {
    Update {
        commit: Some(text.into()),
        ..Default::default()
    }
}
fn commit_transaction(target: Target, serial: u32, text: &str) -> Transaction {
    Transaction {
        target,
        serial,
        update: commit_update(text),
    }
}
fn transient_source_weak(window: &HeadlessMutator) -> std::sync::Weak<str> {
    let display = window.mutator.composition.display.borrow();
    Arc::downgrade(
        &display
            .as_ref()
            .unwrap()
            .overlay
            .as_ref()
            .unwrap()
            .rows
            .source,
    )
}
#[test]
fn international_initial_closed_field_and_preedit_submissions_notice_once_and_settle() {
    seeddesk_test_seal::seal_test!();
    for overlay in [false, true] {
        let (mut window, _) = composer();
        window.mutator.select_settings();
        window.mutator.select_settings_page(SettingsPage::General);
        window.mutator.settings.general_path_focused = true;
        let source = if overlay {
            "committed".repeat(200)
        } else {
            "a".repeat(4200)
        };
        window.mutator.settings.path_editor = Editor::with_text(source.clone());
        window.mutator.sync_composition_context();
        window.mutator.font.disconnect_editor_worker_for_test();
        window.mutator.notice = None;
        if overlay {
            // Each wire string fits Wayland's message bound; the combined
            // committed source and transient paragraph still exceed 4096.
            window.compose(preedit(&"次".repeat(1000)));
        }
        let mut notices = 0;
        for _ in 0..6 {
            window.mutator.frames.invalidate();
            window.draw();
            if let Some(notice) = window.mutator.notice.take() {
                assert!(notice.contains("text layout worker stopped"), "{notice}");
                notices += 1;
            }
        }
        assert_eq!(notices, 1, "closed initial submit, overlay={overlay}");
        assert!(!window.mutator.font.editor_layout_pending());
        assert!(!window.mutator.composition.layout_pending());
        assert_eq!(window.mutator.settings.path_editor.text(), source);
        if overlay {
            assert_eq!(
                window.mutator.composition.preedit.as_ref().unwrap().text,
                "次".repeat(1000),
                "failed presentation preserves the uncommitted source"
            );
        }
    }
}
#[test]
fn international_revealed_sign_in_credentials_have_no_composition_or_retained_layout_owner() {
    seeddesk_test_seal::seal_test!();
    let (mut window, _) = composer();
    window.mutator.settings_open = true;
    window.mutator.select_settings_page(SettingsPage::Providers);
    window.mutator.settings.accounts_open = Some(crate::AccountProvider::Claude);
    let panel = &mut window.mutator.settings.accounts.claude;
    panel.login = Some(crate::AccountLogin::Claude(crate::ClaudeLogin::for_test()));
    panel.login_progress = Some(crate::LoginProgress::Waiting {
        url: "https://example.invalid/".into(),
        code: None,
    });
    panel.code = Editor::with_text("secret-العربية-e\u{301}".repeat(260));
    window.mutator.sync_composition_context();
    assert!(window.mutator.composition.context.is_none());
    window.draw();
    let area = account_code_area(
        window.mutator.sidebar_width,
        window.mutator.width as i32,
        window.mutator.settings_page_top(),
    );
    window
        .mutator
        .click_sign_in_code_field((f64::from(area.x + 20), f64::from(area.y + 8)), false);
    window.draw();
    let code = &window.mutator.settings.accounts.claude.code;
    assert!(code.text().is_char_boundary(code.caret()));
    assert!(!window.mutator.font.retains_editor(code));
    assert!(!crate::frontend::international::has_painted_editor(code));
    assert!(window.mutator.composition.display.borrow().is_none());
    assert!(window.mutator.composition.context.is_none());
}
#[test]
fn international_preedit_wire_batches_are_transient_and_commit_is_one_undo_step() {
    seeddesk_test_seal::seal_test!();
    let (mut window, index) = composer();
    window.type_text("before ");
    let source = window.mutator.chats[index].chat.input.text().to_owned();
    let undo = window.mutator.chats[index].chat.input_history.undo.len();
    let draft_revision = window.mutator.chats[index].chat.draft_revision.get();
    window.compose(preedit("にほん"));
    assert_eq!(window.mutator.chats[index].chat.input.text(), source);
    assert_eq!(
        window.mutator.chats[index].chat.input_history.undo.len(),
        undo
    );
    assert_eq!(
        window.mutator.chats[index].chat.draft_revision.get(),
        draft_revision
    );
    assert_eq!(
        window.mutator.composition.preedit.as_ref().unwrap().text,
        "にほん"
    );
    window.keep_frame("japanese-preedit");
    window.press_key(Keysym::Return, None);
    assert_eq!(
        window.mutator.chats[index].chat.input.text(),
        source,
        "preedit cannot be sent"
    );
    window.compose(commit_update("日本 e\u{301}"));
    assert!(window.mutator.composition.preedit.is_none());
    assert_eq!(
        window.mutator.chats[index].chat.input.text(),
        format!("{source}日本 e\u{301}")
    );
    assert_eq!(
        window.mutator.chats[index].chat.input_history.undo.len(),
        undo + 1
    );
    window.ctrl_key(Keysym::z);
    assert_eq!(window.mutator.chats[index].chat.input.text(), source);
}
#[test]
fn international_cancel_focus_change_and_stale_transactions_never_edit_source() {
    seeddesk_test_seal::seal_test!();
    let (mut window, index) = composer();
    window.type_text("owned UTF8 👩\u{200d}💻");
    window.compose(preedit("مرحبا"));
    let old = window.mutator.composition.context.as_ref().unwrap().target;
    window.compose(Update::default());
    assert!(window.mutator.composition.preedit.is_none());
    window.compose(preedit("候補"));
    window.composition_leave();
    assert!(window.mutator.composition.preedit.is_none());
    assert!(!window
        .mutator
        .apply_input_transaction(commit_transaction(old, 1, "wrong")));
    assert_eq!(
        window.mutator.chats[index].chat.input.text(),
        "owned UTF8 👩\u{200d}💻"
    );
    window.mutator.open_find();
    window.mutator.sync_composition_context();
    assert!(!window
        .mutator
        .apply_input_transaction(commit_transaction(old, 2, "wrong")));
    assert!(window
        .mutator
        .find
        .as_ref()
        .unwrap()
        .query
        .text()
        .is_empty());
}
#[test]
fn international_large_selection_omits_surrounding_but_commit_and_utf8_remain_exact() {
    seeddesk_test_seal::seal_test!();
    let (mut window, index) = composer();
    let text = "選択".repeat(2000);
    window.mutator.chats[index].chat.input = Editor::with_text(text.clone());
    window.mutator.chats[index].chat.input.select_all();
    window.mutator.sync_composition_context();
    let context = window.mutator.composition.context.as_ref().unwrap();
    assert!(context.surrounding.is_none());
    let target = context.target;
    assert!(window
        .mutator
        .apply_input_transaction(commit_transaction(target, 1, "e\u{301} 日本")));
    assert_eq!(
        window.mutator.chats[index].chat.input.text(),
        "e\u{301} 日本"
    );
    window.mutator.undo_input();
    assert_eq!(window.mutator.chats[index].chat.input.text(), text);
}
#[test]
fn international_transcript_geometry_hits_bidi_graphemes_and_copies_original_utf8() {
    seeddesk_test_seal::seal_test!();
    let (mut window, index) = composer();
    let text = "Latin e\u{301} العربية עברית हिन्दी 日本 👩\u{200d}💻";
    window.mutator.chats[index]
        .chat
        .messages
        .push(test_message(Speaker::User, text));
    window.mutator.chats[index].chat.invalidate_layout();
    let layout = layout_transcript(
        &window.mutator.font,
        &window.mutator.chats[index].chat,
        window.mutator.sidebar_width,
        window.mutator.width as i32,
        window.mutator.height as i32,
        window.mutator.transcript_top(),
        false,
        None,
        1,
        1.0,
    );
    let mut selection = LineSelection::begin(TextPosition { line: 0, byte: 0 });
    let last = layout.blocks[0].lines.last().unwrap();
    selection.drag_to(TextPosition {
        line: layout.blocks[0].lines.len() - 1,
        byte: last.text.len(),
    });
    assert_eq!(
        try_selected_transcript_text(selection, &layout, 64 * 1024).unwrap(),
        text
    );
    for line in layout.blocks[0].lines.iter() {
        let shaped = line.shaped.as_ref().unwrap();
        for cluster in &shaped.clusters {
            let caret = Caret {
                byte: cluster.source.start,
                affinity: Affinity::Leading,
            };
            assert!(shaped.caret_x(caret).unwrap().is_finite());
            assert!(seeddesk_ui::text_layout::grapheme_boundaries(&line.text)
                .contains(&shaped.hit_test(cluster.x + cluster.width * 0.25).byte));
        }
        assert!(
            shaped.glyphs.iter().all(|g| g.glyph != 0),
            "all fixture scripts have bundled coverage"
        );
    }
    window.keep_frame("mixed-script-transcript");
}

#[test]
fn international_empty_question_pages_have_distinct_editable_lifetimes() {
    seeddesk_test_seal::seal_test!();
    use crate::questions::{Question, QuestionCard, QuestionOrigin, QuestionState};
    let (mut window, index) = composer();
    window.attach_host(index);
    window.mutator.chats[index].shared.owner_active = true;
    let question = Question {
        id: "a".into(),
        header: "Direction".into(),
        text: "Choose".into(),
        options: Vec::new(),
    };
    let cards = vec![QuestionCard {
        key: "18181818181818181818181818181818".into(),
        connection: "connection".into(),
        thread: "root".into(),
        turn: "turn".into(),
        item: "item".into(),
        delegated: false,
        origin: QuestionOrigin::AsyncMessage,
        state: QuestionState::Pending,
        reply: None,
        replied_at_unix_ms: None,
        routing: Default::default(),
        wishlist: None,
        dependency_approval: None,
        questions: vec![
            question.clone(),
            Question {
                id: "b".into(),
                ..question
            },
        ],
    }];
    window.snapshot_questions(index, cards);
    window.mutator.prepare_question_frame();
    window.draw();
    window.advance(Duration::from_millis(500));
    window.mutator.settle_question_presentation();
    window.mutator.act_on_question(QuestionControl::Open(0, 0));
    window.mutator.prepare_question_frame();
    window.draw();
    window.advance(Duration::from_millis(500));
    window.mutator.settle_question_presentation();
    assert!(window.mutator.active_question_panel().is_some());
    window.mutator.sync_composition_context();
    let first = window.mutator.composition.context.as_ref().unwrap().target;
    window
        .mutator
        .composition
        .pending
        .push_back(commit_transaction(first, 1, "wrong-page"));
    window.mutator.act_on_question(QuestionControl::Page(1));
    window.mutator.settle_international_input();
    assert_ne!(
        window.mutator.composition.context.as_ref().unwrap().target,
        first
    );
    assert!(window
        .mutator
        .active_question_panel()
        .unwrap()
        .answers
        .iter()
        .all(|a| a.draft.input.text().is_empty()));
}
#[test]
fn international_reopening_an_empty_composer_rejects_its_prior_queued_batch() {
    seeddesk_test_seal::seal_test!();
    let (mut window, index) = composer();
    let first = window.mutator.composition.context.as_ref().unwrap().target;
    window
        .mutator
        .composition
        .pending
        .push_back(commit_transaction(first, 1, "retired"));
    window.mutator.select_chat(index);
    window.mutator.chats[index].chat.input = Editor::default();
    window.mutator.chats[index].chat.invalidate_draft_layout();
    window.mutator.settle_international_input();
    assert!(window.mutator.chats[index].chat.input.text().is_empty());
    assert_ne!(
        window.mutator.composition.context.as_ref().unwrap().target,
        first
    );
}
#[test]
fn international_preedit_uses_contextual_row_geometry_and_publishes_caret_without_delay() {
    seeddesk_test_seal::seal_test!();
    let (mut window, index) = composer();
    window.type_text("العربية suffix");
    window.mutator.chats[index]
        .chat
        .input
        .set_selection("العربية".len(), 0);
    window.mutator.restart_caret();
    window.compose(preedit("مرحبا"));
    window.draw();
    let caret = window.mutator.composition.caret.get().unwrap();
    let context = window.mutator.composition.context.as_ref().unwrap();
    assert_eq!(
        (context.cursor_rectangle.x, context.cursor_rectangle.y),
        (caret.x, caret.y)
    );
    assert_eq!(
        window.mutator.chats[index].chat.input.text(),
        "العربية suffix"
    );
    window.keep_frame("arabic-contextual-preedit");
    let (source, first_line) = {
        let display = window.mutator.composition.display.borrow();
        let overlay = display.as_ref().unwrap().overlay.as_ref().unwrap();
        (overlay.rows.source.clone(), overlay.rows.layouts[0].clone())
    };
    let selected_frame = window.window_frame();
    window.compose(preedit_cursor(
        "مرحبا",
        "مرحبا".len() as i32,
        "مرحبا".len() as i32,
    ));
    window.draw();
    {
        let display = window.mutator.composition.display.borrow();
        let overlay = display.as_ref().unwrap().overlay.as_ref().unwrap();
        assert!(
            Arc::ptr_eq(&source, &overlay.rows.source),
            "cursor metadata must reuse source"
        );
        assert!(
            Arc::ptr_eq(&first_line, &overlay.rows.layouts[0]),
            "cursor metadata must reuse shaping and index"
        );
    }
    assert_ne!(window.mutator.composition.caret.get().unwrap(), caret);
    assert!(selected_frame.differing_pixels(&window.window_frame(), None) > 0);
}

/// Desktop IME candidate windows, magnifier, and typing sparks read the window's reported caret;
/// between a keystroke and the next painted frame, report the last painted caret rather than a
/// fallback corner.
#[test]
fn international_typing_states_only_painted_carets_to_the_desktop() {
    seeddesk_test_seal::seal_test!();
    let (mut window, _) = composer();
    window.draw();
    let mut painted: Vec<[i32; 4]> = Vec::new();
    let mut note_painted = |window: &HeadlessMutator| {
        let caret = window
            .mutator
            .composition
            .caret
            .get()
            .expect("the frame painted the caret");
        painted.push([caret.x, caret.y, caret.width, caret.height]);
    };
    note_painted(&window);
    for character in ["t", "y", "p", "e"] {
        // The key's own turn tells the desktop before the frame is drawn.
        window.type_text(character);
        window.draw();
        note_painted(&window);
    }
    let carets = window.composition_carets();
    let stated: Vec<[i32; 4]> = carets.iter().copied().filter(|c| c[3] > 0).collect();
    for caret in &stated {
        assert!(
            painted.contains(caret),
            "the window stated the caret {caret:?}, which no frame painted \
             (painted {painted:?}; every caret stated {carets:?})"
        );
    }
    assert_ne!(painted.first(), painted.last(), "typing moved the caret");
    assert_eq!(
        stated.last(),
        painted.last(),
        "the desktop learns where the caret got to"
    );
}

#[test]
fn international_done_precedes_a_returned_printable_key_before_settle() {
    seeddesk_test_seal::seal_test!();
    let (mut window, index) = composer();
    window.type_text("before ");
    let before = window.mutator.chats[index].chat.input_history.undo.len();
    window.compose_then_key(commit_update("日本"), Keysym::exclam, Some("!"));
    assert_eq!(
        window.mutator.chats[index].chat.input.text(),
        "before 日本!"
    );
    assert_eq!(
        window.mutator.chats[index].chat.input_history.undo.len(),
        before + 2
    );
    assert!(window.mutator.composition.pending.is_empty());
    assert!(window.mutator.composition.preedit.is_none());
}

#[test]
fn international_long_preedit_keeps_the_actual_cursor_and_hidden_cursor_is_not_painted() {
    seeddesk_test_seal::seal_test!();
    let (mut window, index) = composer();
    window.type_text("prefix ");
    let text = format!("{}日本e\u{301}", "候補".repeat(670));
    window.compose(preedit_cursor(&text, text.len() as i32, text.len() as i32));
    window.draw();
    {
        let display = window.mutator.composition.display.borrow();
        let shown = display.as_ref().unwrap();
        assert_eq!(shown.cursor, Some(shown.preedit.end));
        assert!(shown.preedit.end > 0);
    }
    assert_eq!(window.mutator.chats[index].chat.input.text(), "prefix ");
    window.keep_frame("long-preedit-cursor-near-end");
    window.compose(preedit_cursor("候補", 0, 0));
    window.draw();
    let visible = window.window_frame();
    window.compose(preedit_cursor("候補", -1, -1));
    window.draw();
    assert!(window
        .mutator
        .composition
        .display
        .borrow()
        .as_ref()
        .unwrap()
        .cursor
        .is_none());
    let hidden = window.window_frame();
    let caret = window.mutator.composition.caret.get().unwrap();
    assert!(
        visible.differing_pixels(&hidden, Some(caret)) > 0,
        "hidden cursor changes the captured caret pixels"
    );
    window.keep_frame("hidden-preedit-cursor");
}

#[test]
fn international_ordinary_keys_preserve_the_editable_lifetime_and_reject_old_source_batches() {
    seeddesk_test_seal::seal_test!();
    let (mut window, index) = composer();
    let target = window.mutator.composition.context.as_ref().unwrap().target;
    window.type_text("abc");
    let typed = window.mutator.composition.context.as_ref().unwrap().target;
    assert_eq!(typed.identity, target.identity);
    assert_ne!(typed.revision, target.revision);
    window.press_key(Keysym::Left, None);
    assert_eq!(
        window
            .mutator
            .composition
            .context
            .as_ref()
            .unwrap()
            .target
            .identity,
        target.identity
    );
    assert!(!window
        .mutator
        .apply_input_transaction(commit_transaction(target, 1, "old")));
    assert_eq!(window.mutator.chats[index].chat.input.text(), "abc");
}

#[test]
fn international_visual_arrows_follow_shaped_bidi_stops_and_keep_affinity() {
    seeddesk_test_seal::seal_test!();
    let (mut window, index) = composer();
    window.type_text("abc العربية xyz");
    window.draw();
    let layout = window.mutator.font.layout_line(
        window.mutator.chats[index].chat.input.text(),
        crate::input_text_size(),
    );
    let mut expected = window.mutator.chats[index].chat.input.caret_position();
    for _ in 0..layout.carets.len() {
        expected = layout.visual_move(expected, false);
        window.press_key(Keysym::Left, None);
        assert_eq!(
            window.mutator.chats[index].chat.input.caret_position(),
            expected
        );
    }
    for _ in 0..layout.carets.len() {
        expected = layout.visual_move(expected, true);
        window.press_key(Keysym::Right, None);
        assert_eq!(
            window.mutator.chats[index].chat.input.caret_position(),
            expected
        );
    }
}

/// The composer's rows once they are completely laid out. A short draft is
/// shaped within the window's own layout pass, so every step finishes work
/// rather than waiting for a background owner.
fn settled_composer_lines(window: &HeadlessMutator, index: usize) -> Vec<Range<usize>> {
    let mutator = &window.mutator;
    let chat = &mutator.chats[index].chat;
    let layout = || {
        chat.message_field_layout_with_rows(
            &mutator.font,
            mutator.sidebar_width,
            mutator.width as i32,
            mutator.field_row_limit().min(crate::PICTURE_ROWS),
        )
    };
    while layout().loading {
        assert!(chat.continue_draft_loading(&mutator.font));
        assert!(
            !chat.draft_geometry.borrow().worker_pending(),
            "a short draft is shaped in the pass itself"
        );
    }
    layout().lines.clone()
}

fn composer_caret(window: &HeadlessMutator, index: usize) -> (Caret, usize, f32) {
    let mutator = &window.mutator;
    let chat = &mutator.chats[index].chat;
    let geometry = chat.message_field_layout_with_rows(
        &mutator.font,
        mutator.sidebar_width,
        mutator.width as i32,
        mutator.field_row_limit().min(crate::PICTURE_ROWS),
    );
    let caret = chat.input.caret_position();
    let row = geometry.caret_line(caret);
    let x = geometry.caret_x(&geometry.lines[row], caret);
    (caret, row, x)
}

#[test]
fn international_arrows_cross_a_soft_wrap_through_one_rows_end_and_the_next_rows_start() {
    seeddesk_test_seal::seal_test!();
    let (mut window, index) = composer();
    window.type_text(&"wrapping words keep going ".repeat(24));
    window.draw();
    let lines = settled_composer_lines(&window, index);
    assert!(
        lines.len() >= 3,
        "the draft wraps onto several rows: {lines:?}"
    );
    assert!(lines.windows(2).all(|pair| pair[0].end == pair[1].start));
    let wrap = lines[0].end;
    let at = |byte, affinity| Caret { byte, affinity };
    window.mutator.chats[index]
        .chat
        .input
        .place_caret(wrap - 1, false);
    window.press_key(Keysym::Right, None);
    let (caret, row, _) = composer_caret(&window, index);
    assert_eq!(
        (caret, row),
        (at(wrap, Affinity::Trailing), 0),
        "the first row's end"
    );
    window.press_key(Keysym::Right, None);
    let (caret, row, x) = composer_caret(&window, index);
    assert_eq!(
        (caret, row),
        (at(wrap, Affinity::Leading), 1),
        "the arrow leaving a row's end reaches the next row"
    );
    assert_eq!(x, 0.0, "at that row's start");
    window.press_key(Keysym::Right, None);
    let (caret, row, _) = composer_caret(&window, index);
    assert!(
        caret.byte > wrap && row == 1,
        "on into the row: {caret:?} on {row}"
    );
    window.press_key(Keysym::Left, None);
    assert_eq!(
        composer_caret(&window, index),
        (at(wrap, Affinity::Leading), 1, 0.0)
    );
    window.press_key(Keysym::Left, None);
    let (caret, row, _) = composer_caret(&window, index);
    assert_eq!((caret, row), (at(wrap, Affinity::Trailing), 0));
    window.press_key(Keysym::Left, None);
    let (caret, row, _) = composer_caret(&window, index);
    assert_eq!((caret.byte, row), (wrap - 1, 0));
    // Down from a row's start stands at the next row's start rather than at
    // the end of the row it left, and the next Down goes on from there.
    window.mutator.chats[index].chat.input.place_caret(0, false);
    window.press_key(Keysym::Down, None);
    assert_eq!(
        composer_caret(&window, index),
        (at(lines[1].start, Affinity::Leading), 1, 0.0)
    );
    window.press_key(Keysym::Down, None);
    assert_eq!(
        composer_caret(&window, index),
        (at(lines[2].start, Affinity::Leading), 2, 0.0)
    );
}

#[test]
fn international_transient_paragraph_keeps_wrapped_isolates_and_multiline_arabic_selection() {
    seeddesk_test_seal::seal_test!();
    for multiline in [false, true] {
        let (mut window, index) = composer();
        window.resize(740, 540);
        let source = if multiline {
            "الأول سلام عليكم\nالثاني العربية\nالثالث عليكم السلام".to_owned()
        } else {
            format!(
                "prefix \u{2067}{}عليكم السلام\u{2069} suffix",
                "العربية سلام ".repeat(24)
            )
        };
        let start = if multiline {
            source.find("سلام").unwrap()
        } else {
            source.find("عليكم").unwrap()
        };
        let end = if multiline {
            source.rfind("عليكم").unwrap()
        } else {
            start + "عليكم".len()
        };
        window.mutator.chats[index].chat.input = Editor::with_text(source.clone());
        window.mutator.chats[index]
            .chat
            .input
            .set_selection(end, start);
        window.mutator.sync_composition_context();
        window.mutator.reveal_message_field_caret();
        window.draw();
        window.compose(Update {
            preedit: Some(Preedit {
                text: "مرحبا".into(),
                cursor_begin: "مرحبا".len() as i32,
                cursor_end: "مرحبا".len() as i32,
            }),
            ..Default::default()
        });
        window.draw();
        let transient = format!("{}مرحبا{}", &source[..start], &source[end..]);
        {
            let display = window.mutator.composition.display.borrow();
            let overlay = display
                .as_ref()
                .unwrap()
                .overlay
                .as_ref()
                .expect("contextual rows");
            assert_eq!(overlay.rows.source.as_ref(), transient);
            let paragraph = seeddesk_ui::text_layout::Paragraph::new(
                Arc::from(transient),
                seeddesk_ui::text_layout::Direction::Auto,
            );
            for (range, actual) in overlay.rows.lines.iter().zip(&overlay.rows.layouts) {
                let expected = window
                    .mutator
                    .font
                    .paragraph_line(
                        &paragraph,
                        range.clone(),
                        crate::input_text_size(),
                        seeddesk_ui::appearance::face(
                            seeddesk_ui::appearance::theme::FaceRole::Interface,
                        ),
                        &[],
                    )
                    .unwrap();
                assert_eq!(
                    actual.as_ref(),
                    &expected,
                    "full paragraph context, row {range:?}"
                );
            }
            assert_eq!(overlay.preedit, start..start + "مرحبا".len());
        }
        assert_eq!(window.mutator.chats[index].chat.input.text(), source);
        window.keep_frame(if multiline {
            "multiline-arabic-replacement"
        } else {
            "wrapped-upstream-isolate-preedit"
        });
    }
}

#[test]
fn international_content_key_fences_same_allocation_edits_outside_surrounding() {
    seeddesk_test_seal::seal_test!();
    let (mut window, index) = composer();
    window.mutator.chats[index].chat.input = Editor::with_text("a".repeat(8000));
    window.mutator.sync_composition_context();
    let old = window.mutator.composition.context.clone().unwrap();
    let editor = &mut window.mutator.chats[index].chat.input;
    let pointer = editor.text().as_ptr();
    editor.set_selection(0, 1);
    editor.insert('b');
    editor.place_caret(8000, false);
    assert_eq!(editor.text().as_ptr(), pointer);
    window.mutator.sync_composition_context();
    let current = window.mutator.composition.context.as_ref().unwrap();
    assert_eq!(old.surrounding, current.surrounding);
    assert_ne!(old.target.revision, current.target.revision);
    assert!(!window
        .mutator
        .apply_input_transaction(commit_transaction(old.target, 1, "stale")));
    assert_eq!(window.mutator.chats[index].chat.input.text().len(), 8000);
}

#[test]
fn international_transient_face_resize_and_cancel_retire_previous_paragraphs() {
    seeddesk_test_seal::seal_test!();
    use seeddesk_ui::appearance::{self, InterfaceFont};
    let _restore = crate::frontend::headless::RestoreAppearance::capture();
    let (mut window, _) = composer();
    window.type_text("Arabic العربية ");
    window.compose(preedit("مرحبا 日本"));
    window.draw();
    let previous = transient_source_weak(&window);
    let mut snapshot = appearance::current();
    snapshot.preferences.interface_font = InterfaceFont::Serif;
    appearance::adopt(snapshot);
    window.mutator.frames.invalidate();
    window.draw();
    assert!(
        previous.upgrade().is_none(),
        "obsolete theme geometry must retire"
    );
    let previous = transient_source_weak(&window);
    window.resize(810, 610);
    assert!(
        previous.upgrade().is_none(),
        "resized transient geometry must retire"
    );
    window.draw();
    let previous = transient_source_weak(&window);
    window.compose(Update::default());
    assert!(
        previous.upgrade().is_none(),
        "cancelled transient source must retire"
    );
    assert!(window.mutator.composition.display.borrow().is_none());
}

#[test]
fn international_identical_commit_collapses_selection_without_source_copy_or_undo() {
    seeddesk_test_seal::seal_test!();
    let (mut window, index) = composer();
    window.type_text("日本");
    let editor = &mut window.mutator.chats[index].chat.input;
    let key = editor.content_key();
    editor.set_selection(0, "日本".len());
    let before = window.mutator.chats[index].chat.input_history.undo.len();
    window.mutator.sync_composition_context();
    window.compose(commit_update("日本"));
    let editor = &window.mutator.chats[index].chat.input;
    assert_eq!(editor.content_key(), key);
    assert_eq!(editor.caret(), "日本".len());
    assert!(editor.selection().is_none());
    assert_eq!(
        window.mutator.chats[index].chat.input_history.undo.len(),
        before
    );
}

pub(super) fn exercise_form(window: &mut HeadlessMutator, field: fn(&Mutator) -> &Editor) {
    window.type_text("ab אב e\u{301}");
    window.draw();
    let editor = field(&window.mutator);
    let source = editor.text().to_owned();
    let selected = editor.selection().unwrap_or(editor.caret()..editor.caret());
    window.compose(preedit("候補 العربية"));
    window.draw();
    assert_eq!(field(&window.mutator).text(), source);
    assert!(window
        .mutator
        .composition
        .display
        .borrow()
        .as_ref()
        .is_some_and(|display| display.overlay.is_some()));
    window.advance(crate::CARET_BLINK_PHASE);
    window.draw();
    assert!(
        window
            .mutator
            .composition
            .display
            .borrow()
            .as_ref()
            .is_some_and(|display| display.overlay.is_some()),
        "preedit remains visible through the ordinary caret blink phase"
    );
    window.compose(Update::default());
    assert!(window.mutator.composition.display.borrow().is_none());
    let old = window.mutator.composition.context.as_ref().unwrap().target;
    window.blur();
    assert!(!window
        .mutator
        .apply_input_transaction(commit_transaction(old, 1, "stale")));
    window.focus();
    assert_ne!(
        window.mutator.composition.context.as_ref().unwrap().target,
        old
    );
    window.compose(commit_update("日本"));
    let mut expected = source;
    expected.replace_range(selected, "日本");
    assert_eq!(field(&window.mutator).text(), expected);
}
#[test]
fn international_plain_forms_keep_preedit_transient_and_fence_focus_lifetimes() {
    seeddesk_test_seal::seal_test!();
    let (mut window, _) = composer();
    window.mutator.open_find();
    exercise_form(&mut window, |m| &m.find.as_ref().unwrap().query);
    window.mutator.close_find();
    window.mutator.open_chat_search();
    exercise_form(&mut window, |m| &m.chat_search.as_ref().unwrap().query);
    window.mutator.close_chat_search();
    window.mutator.begin_chat_rename();
    exercise_form(&mut window, |m| &m.rename.as_ref().unwrap().editor);
    window.mutator.cancel_chat_rename();
    window.mutator.select_settings();
    window.mutator.select_settings_page(SettingsPage::General);
    window.mutator.settings.general_path_focused = true;
    exercise_form(&mut window, |m| &m.settings.path_editor);
    window.mutator.select_settings_page(SettingsPage::Providers);
    window.mutator.settings.accounts_open = Some(crate::AccountProvider::Claude);
    window
        .mutator
        .begin_account_rename(crate::AccountProvider::Claude, 0);
    exercise_form(&mut window, |m| {
        &m.settings.account_rename().unwrap().1.editor
    });
}
#[test]
fn international_broadcast_and_template_name_use_their_own_composition_targets() {
    seeddesk_test_seal::seal_test!();
    let (mut window, a) = composer();
    let b = window.store_chat("78787878787878787878787878787878");
    window.mutator.chat_selection.chats = vec![
        window.mutator.chats[a].identity().to_owned(),
        window.mutator.chats[b].identity().to_owned(),
    ];
    window.mutator.active_chat = None;
    exercise_form(&mut window, |m| &m.broadcast.input);
    assert!(window.mutator.chats[a].chat.input.text().is_empty());
    window.mutator.select_chat(a);
    window.mutator.chats[a]
        .chat
        .push_user_message("opening for template");
    window.mutator.begin_template_naming();
    exercise_form(&mut window, |m| match m.template_dialog.as_ref().unwrap() {
        TemplateDialog::Naming { name, .. } => name,
        _ => panic!("naming"),
    });
}
#[test]
fn international_wishlist_and_release_search_keep_composition_in_the_focused_field() {
    seeddesk_test_seal::seal_test!();
    let (mut window, _) = composer();
    let store = crate::harness_wishlist::WishlistStore::open(
        &window.mutator.chat_store.shared_state_directory,
    )
    .unwrap();
    let entry = store
        .add(
            crate::harness_wishlist::Contributor::chat("79797979797979797979797979797979"),
            "fixture",
            "gap",
            "improvement",
            "benefit",
        )
        .unwrap();
    window.mutator.open_wishlist_entry(&entry.id);
    window.settle_filesystem();
    window.mutator.wishlist.as_mut().unwrap().comment_focused = true;
    exercise_form(&mut window, |m| &m.wishlist.as_ref().unwrap().comment);
}
#[test]
fn international_preedit_attachment_keeps_measured_height_position_and_original_source() {
    seeddesk_test_seal::seal_test!();
    let (mut window, index) = composer();
    let mark = char::from_u32(crate::PICTURE_MARK_FIRST).unwrap();
    let source = format!("before {mark} العربية");
    let chat = &mut window.mutator.chats[index].chat;
    chat.input = Editor::with_text(source.clone());
    chat.input.place_caret(0, false);
    chat.pictures
        .push(crate::tests_prelude::picture(mark, "fixture.png", 240, 160));
    chat.invalidate_draft_layout();
    window.draw();
    window.compose(preedit("候補"));
    window.draw();
    let display = window.mutator.composition.display.borrow();
    let overlay = display.as_ref().unwrap().overlay.as_ref().unwrap();
    assert!(overlay.rows.heights.iter().any(|rows| *rows > 1));
    let positions: Vec<_> = overlay
        .rows
        .object_positions
        .iter()
        .flat_map(|row| row.iter())
        .collect();
    assert_eq!(positions.len(), 1);
    assert_eq!(positions[0].0, mark);
    assert!(positions[0].1 > 0.0);
    assert_eq!(window.mutator.chats[index].chat.input.text(), source);
    assert_eq!(window.mutator.chats[index].chat.pictures[0].width, 240);
}
