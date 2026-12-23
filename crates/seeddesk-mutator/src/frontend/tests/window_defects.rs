use super::*;
use crate::frontend::headless::{accepted_host_command, HeadlessMutator, RestoreAppearance};

#[track_caller]
fn deliver_paste(
    window: &mut HeadlessMutator,
    destination: crate::PasteDestination,
    chat_identity: &str,
    text: &str,
) {
    deliver_paste_event(
        window,
        destination,
        chat_identity,
        Ok(PastedContent::Text(text.to_owned())),
    );
}

fn test_storage_location(prefix: &str, row: usize) -> WorktreeStorageLocation {
    WorktreeStorageLocation {
        base: PathBuf::from(format!("{prefix}{row}")),
        storage: PathBuf::from(format!("{prefix}{row}/chats")),
        is_default: false,
        placement_candidate: true,
        filesystem_device: None,
        available_bytes: None,
        growth_reservation_bytes: 0,
        shared_growth_reservation_bytes: 0,
        projected_available_bytes: None,
        unavailable_reason: None,
        unsafe_base: None,
    }
}

#[test]
fn clipboard_and_paste_session_isolation() {
    seeddesk_test_seal::seal_test!();
    // 1. Global search pastes owned & external text without an open chat, sanitizing control chars.
    let mut window = HeadlessMutator::open();
    window.focus();
    assert!(window.mutator.active_chat.is_none());
    window.ctrl_shift_key(Keysym::F, true);
    for owned in [true, false] {
        for (copied, expected) in [("needle\r\n", "needle "), ("a\tb", "a b"), ("", "a b")] {
            window.ctrl_key(Keysym::a);
            if owned {
                assert!(window.mutator.set_clipboard(copied.to_owned()));
            } else {
                window.offer_selection(&[("text/plain;charset=utf-8", copied.as_bytes())]);
            }
            window.ctrl_key(Keysym::v);
            if !owned {
                let pastes = crate::frontend::headless::Lane::Pastes;
                assert_eq!(window.run(pastes), CHAT_SEARCH_PASTE_TARGET);
                window.deliver(pastes);
                window.mutator.poll_pastes();
            }
            let query = &window.mutator.chat_search.as_ref().unwrap().query;
            assert_eq!(query.text(), expected, "owned={owned}, copied={copied:?}");
            assert!(!query.text().chars().any(char::is_control));
            if copied.is_empty() {
                assert_eq!(query.selected_text(), Some(expected));
            }
        }
    }
    window.mutator.close_chat_search();

    // 2. Search paste refuses images and cannot leak into a hidden draft after closing.
    let identity = "00000000000000000000000000000114";
    let index = window.store_chat(identity);
    window.mutator.select_chat(index);
    window.type_text("hidden draft");
    window.ctrl_shift_key(Keysym::F, true);
    let reads_before = window.selection_reads().len();
    let png = seeddesk_core::png::encode_rgba(2, 2, &[9; 16]).unwrap();
    window.offer_selection(&[("image/png", &png)]);
    window.ctrl_key(Keysym::v);
    assert!(window.mutator.notice.is_some());
    assert_eq!(
        window.mutator.chats[index].chat.input.text(),
        "hidden draft"
    );
    assert!(window.mutator.chats[index].chat.pictures.is_empty());
    assert_eq!(window.selection_reads().len(), reads_before);

    let destination = window.mutator.paste_destination(CHAT_SEARCH_PASTE_TARGET);
    window.mutator.chat_search = None;
    deliver_paste(
        &mut window,
        destination,
        CHAT_SEARCH_PASTE_TARGET,
        "late query",
    );
    assert_eq!(
        window.mutator.chats[index].chat.input.text(),
        "hidden draft"
    );

    // 3. Clipboard completion cannot follow a replaced chat field (draft, rename, search, Find).
    let draft = window.mutator.paste_destination(identity);
    window.mutator.begin_chat_rename();
    let rename = window.mutator.paste_destination(identity);
    deliver_paste(&mut window, draft, identity, "late draft");
    assert_eq!(
        window.mutator.chats[index].chat.input.text(),
        "hidden draft"
    );
    assert!(window
        .mutator
        .rename
        .as_ref()
        .unwrap()
        .editor
        .text()
        .is_empty());
    window.mutator.cancel_chat_rename();
    window.mutator.begin_chat_rename();
    let before = window.mutator.rename.as_ref().unwrap().editor.clone();
    deliver_paste(&mut window, rename, identity, "old name");
    assert_eq!(window.mutator.rename.as_ref().unwrap().editor, before);
    window.mutator.cancel_chat_rename();

    window.mutator.open_chat_search();
    let search = window.mutator.paste_destination(CHAT_SEARCH_PASTE_TARGET);
    window.mutator.close_chat_search();
    window.mutator.open_chat_search();
    let before_search = window
        .mutator
        .chat_search
        .as_ref()
        .unwrap()
        .query
        .text()
        .to_owned();
    deliver_paste(&mut window, search, CHAT_SEARCH_PASTE_TARGET, "old query");
    assert_eq!(
        window.mutator.chat_search.as_ref().unwrap().query.text(),
        before_search
    );
    window.mutator.close_chat_search();

    window.mutator.chats[index].chat = answered("findable transcript");
    window.mutator.chats[index]
        .chat
        .input
        .insert_str("retained draft");
    window.mutator.open_find();
    let find_dest = window.mutator.paste_destination(identity);
    window.mutator.close_find();
    deliver_paste(&mut window, find_dest, identity, "old Find");
    assert_eq!(
        window.mutator.chats[index].chat.input.text(),
        "retained draft"
    );
    window.mutator.open_find();
    let old_find = window.mutator.paste_destination(identity);
    window.mutator.close_find();
    window.mutator.open_find();
    deliver_paste(&mut window, old_find, identity, "old session");
    assert!(window
        .mutator
        .find
        .as_ref()
        .unwrap()
        .query
        .text()
        .is_empty());
    window.mutator.close_find();

    // 4. Settings paste stays fenced to its page, panel session, and provider backend.
    window.mutator.select_settings();
    window.settle();
    for destination_page in [
        SettingsPage::Storage,
        SettingsPage::Providers,
        SettingsPage::General,
    ] {
        let requested = window.mutator.paste_destination("");
        window.mutator.select_settings_page(destination_page);
        deliver_paste(&mut window, requested, "", "/late/path");
        assert!(window.mutator.settings.path_editor.text().is_empty());
        assert!(window
            .mutator
            .settings
            .storage_path_editor
            .text()
            .is_empty());
    }
    let before_close = window.mutator.paste_destination("");
    window.mutator.settings_open = false;
    window.mutator.select_settings();
    window.settle();
    deliver_paste(&mut window, before_close, "", "/previous/panel");
    assert!(window.mutator.settings.path_editor.text().is_empty());
    window.mutator.select_settings_page(SettingsPage::Providers);
    window.mutator.edit_provider_path(Backend::Codex);
    let codex = window.mutator.paste_destination("");
    window.mutator.edit_provider_path(Backend::Claude);
    let before = window.mutator.settings.provider_path_editor.clone();
    deliver_paste(&mut window, codex, "", "/old/backend");
    assert_eq!(window.mutator.settings.provider_path_editor, before);
}

#[test]
fn transcript_sweep_and_sign_off_soak_handlers() {
    seeddesk_test_seal::seal_test!();
    // Click keeps following newest; drag sweep holds position & selection across new text.
    let mut window = HeadlessMutator::open();
    let index = window.store_chat("00000000000000000000000000000214");
    window.attach_host(index);
    window.mutator.select_chat(index);
    while window.host_request().is_some() {}
    window.focus();
    window.mutator.chats[index].chat.messages.push(test_message(
        Speaker::Agent,
        "a passage that keeps streaming\n".repeat(60),
    ));
    window.mutator.chats[index].chat.invalidate_layout();
    window.draw();
    let (from, to) = {
        let entry = &window.mutator.chats[index];
        let layout = layout_transcript(
            &window.mutator.font,
            &entry.chat,
            window.mutator.sidebar_width,
            window.mutator.width as i32,
            window.mutator.question_transcript_height(),
            window.mutator.transcript_top(),
            false,
            chat_background_tasks_block(entry),
            window.mutator.field_rows(),
            window.mutator.scale,
        );
        let placed = placed_transcript_lines(
            &layout,
            window.mutator.sidebar_width,
            window.mutator.width as i32,
            layout.offset_from_end(entry.chat.scroll),
        );
        let line = placed
            .iter()
            .find(|line| {
                line.top > window.mutator.transcript_top() + 30 && line.line.text.len() > 10
            })
            .unwrap();
        let y = f64::from(line.top + line.line.height / 2);
        (
            (f64::from(line.left + 2), y),
            (f64::from(line.left + 90), y),
        )
    };
    window.sweep(from, from);
    assert_eq!(
        window.mutator.chats[index].chat.scroll,
        TranscriptScroll::Newest
    );
    window.advance(Duration::from_secs(1));
    window.sweep(from, to);
    let chat = &window.mutator.chats[index].chat;
    assert!(!chat.selection.unwrap().is_empty());
    assert_ne!(chat.scroll, TranscriptScroll::Newest);
    let held = chat.scroll;
    let position = window.mutator.transcript_position(from);
    let selection = chat.selection;
    window.mutator.chats[index].chat.messages[0]
        .text
        .push_str("later arriving text\n");
    window.mutator.chats[index].chat.invalidate_layout();
    window.draw();
    assert_eq!(window.mutator.chats[index].chat.scroll, held);
    assert_eq!(window.mutator.chats[index].chat.selection, selection);
    assert_eq!(window.mutator.transcript_position(from), position);

    // FlakeSignOff and SoakDecision host acceptances reach window handlers and clear notice.
    let soak = test_soak_consent_wire();
    window.mutator.chats[index].shared.pending_soak = Some(soak.clone());
    for command in [
        ChatHostWireCommand::FlakeSignOff {
            targets: Vec::new(),
            scope: FlakeSignOffScope::Tests,
        },
        ChatHostWireCommand::SoakDecision {
            operation_id: soak.operation_id.clone(),
            digest: soak.digest.clone(),
            decision: crate::SoakDecisionWire::Deny,
        },
    ] {
        window.mutator.notice = Some(crate::frontend::notice::Notice::raw(
            "This chat was busy; press again.".to_owned(),
        ));
        window
            .mutator
            .request_private_chat_host(index, command)
            .unwrap();
        let request = std::iter::from_fn(|| window.host_request())
            .find(|request| !matches!(request.command, ChatHostWireCommand::Snapshot { .. }))
            .unwrap();
        let response = accepted_host_command(&request, "decision recorded");
        window.answer_host(request, response);
        window.mutator.poll_frontend_host_operations();
        assert_eq!(window.mutator.notice, None);
    }
    assert!(window.mutator.chats[index].shared.pending_soak.is_none());
}

#[test]
fn settings_navigation_mount_storage_removal_and_unsafe_permissions() {
    use seeddesk_core::storage_base::BasePermissionProblem;
    use seeddesk_locale::{presentation, Language, Preferences};
    seeddesk_test_seal::seal_test!();

    // 1. Wheel, arrows, PageUp/Down, and Home/End path editing across settings pages.
    let mut window = HeadlessMutator::open();
    window.focus();
    window.resize(1280, 720);
    window.mutator.settings_open = true;
    window.mutator.settings.mounts = (0..20)
        .map(|row| PathBuf::from(format!("/mount/{row}")))
        .collect();
    window.mutator.settings.worktree_storage = (0..20)
        .map(|row| test_storage_location("/storage/", row))
        .collect();
    window.mutator.settings.servers.reading = Some(crate::gate_runners::ServersReading {
        rows: (0..12)
            .map(|row| crate::gate_runners::ServerRow {
                listed: crate::gate_runners::ListedServer::new(&format!("server-{row}")),
                readiness: None,
                details: crate::gate_runners::DetailsAnswer::NotYet,
            })
            .collect(),
        list_error: None,
    });
    for page in [
        SettingsPage::General,
        SettingsPage::Storage,
        SettingsPage::Providers,
        SettingsPage::Servers,
    ] {
        window.mutator.settings.page = page;
        let offset = |window: &HeadlessMutator| match page {
            SettingsPage::General => window.mutator.settings.scroll,
            SettingsPage::Storage => window.mutator.settings.storage_scroll,
            SettingsPage::Providers => window.mutator.settings.provider_scroll,
            SettingsPage::Servers => window.mutator.settings.servers.scroll,
            SettingsPage::Backup => unreachable!(),
        };
        let (step, page_step, end) = match page {
            SettingsPage::Servers => {
                let layout = window.mutator.servers_layout_now();
                let step = crate::servers_scroll_step() as usize;
                (
                    step,
                    layout.viewport.height as usize - step,
                    layout.max_scroll() as usize,
                )
            }
            SettingsPage::Providers => (1, 1, Backend::ALL.len() - 1),
            SettingsPage::General => {
                let bar = window.mutator.settings_layout_now().scrollbar;
                (
                    seeddesk_ui::appearance::metric(24) as usize,
                    bar.visible as usize,
                    (bar.total - bar.visible).max(0) as usize,
                )
            }
            SettingsPage::Storage => {
                let bar = window
                    .mutator
                    .scrollbar(ScrollBand::SettingsStorage)
                    .unwrap();
                (
                    1,
                    bar.visible as usize,
                    (bar.total - bar.visible).max(0) as usize,
                )
            }
            SettingsPage::Backup => unreachable!(),
        };
        window.press_key(Keysym::Down, None);
        assert_eq!(offset(&window), step, "{page:?}");
        window.press_key(Keysym::Up, None);
        assert_eq!(offset(&window), 0, "{page:?}");
        window.press_key(Keysym::Page_Down, None);
        assert_eq!(offset(&window), page_step.min(end), "{page:?}");
        window.press_key(Keysym::Page_Up, None);
        assert_eq!(offset(&window), 0);
        window.wheel((600.0, 400.0), 1);
        assert!(offset(&window) > 0, "{page:?}");
        window.wheel((600.0, 400.0), -1);
        assert_eq!(offset(&window), 0, "{page:?}");
        window.mutator.scroll_settings(i32::MAX);
        assert_eq!(offset(&window), end, "{page:?}");
        window.mutator.scroll_settings(i32::MIN);
        assert_eq!(offset(&window), 0);
    }

    for page in [SettingsPage::General, SettingsPage::Storage] {
        window.mutator.settings.page = page;
        assert!(!window.mutator.settings.general_path_focused);
        window.type_text("/typed/path/whole");
        window.mutator.settings.scroll = 60;
        window.mutator.settings.storage_scroll = 2;
        let band = if page == SettingsPage::General {
            ScrollBand::SettingsGeneral
        } else {
            ScrollBand::SettingsStorage
        };
        let offset = window.mutator.scrollbar(band).unwrap().offset;
        assert!(offset > 0);
        let text = window
            .mutator
            .settings
            .settings_path_editor()
            .unwrap()
            .text()
            .to_owned();
        window.press_key(Keysym::Home, None);
        assert_eq!(
            window
                .mutator
                .settings
                .settings_path_editor()
                .unwrap()
                .caret(),
            0
        );
        assert_eq!(window.mutator.scrollbar(band).unwrap().offset, offset);
        window.press_key(Keysym::End, None);
        assert_eq!(
            window
                .mutator
                .settings
                .settings_path_editor()
                .unwrap()
                .caret(),
            text.len()
        );
        assert_eq!(window.mutator.scrollbar(band).unwrap().offset, offset);
    }

    // 2. Unsafe storage permission problems surface security warnings and chmod fixes in EN & DE.
    window.mutator.settings.page = SettingsPage::Storage;
    window.mutator.settings.storage_scroll = 0;
    window.mutator.settings.worktree_storage = [
        (true, Some(BasePermissionProblem::OthersCanWrite)),
        (false, Some(BasePermissionProblem::EveryoneCanWrite)),
        (false, Some(BasePermissionProblem::RootOwnedOthersCanWrite)),
        (false, Some(BasePermissionProblem::OtherAccount)),
    ]
    .into_iter()
    .enumerate()
    .map(|(row, (is_default, unsafe_base))| WorktreeStorageLocation {
        is_default,
        unavailable_reason: Some("unavailable".to_owned()),
        unsafe_base,
        ..test_storage_location("/storage/", row)
    })
    .collect();
    for (language, unsafe_word, default_word) in [
        (Language::English, "Unsafe", "Default"),
        (Language::German, "Unsicher", "Standard"),
    ] {
        let preferences = Preferences {
            language,
            ..Preferences::default()
        };
        presentation::with_preferences(&preferences, || {
            window.mutator.frames.invalidate();
            window.draw();
            let lines: Vec<&str> = window
                .mutator
                .shown_text
                .shown
                .lines()
                .iter()
                .map(|line| &*line.text)
                .collect();
            for required in [
                (default_word, "chmod g-w"),
                (unsafe_word, "chmod o-w"),
                (unsafe_word, "chmod go-w"),
            ] {
                assert!(
                    lines
                        .iter()
                        .any(|line| line.contains(required.0) && line.contains(required.1)),
                    "missing {required:?} in {lines:?}"
                );
            }
            assert!(
                lines
                    .iter()
                    .filter(|line| line.contains(unsafe_word))
                    .count()
                    >= 4,
                "all four unsafe storage locations must be flagged: {lines:?}"
            );
        });
    }

    // 3. Short 640x480 General page reaches & removes stored last mount and drags thumb to top.
    let mut window = HeadlessMutator::open();
    window.focus();
    window.resize(640, 480);
    let parent =
        tempfile::TempDir::new_in(seeddesk_mutator_backend::agent_home_directory().unwrap())
            .unwrap();
    let parent_root = std::fs::canonicalize(parent.path()).unwrap();
    let mounts = (0..3)
        .map(|index| {
            let path = parent_root.join(format!("mount-{index}"));
            std::fs::create_dir(&path).unwrap();
            path
        })
        .collect::<Vec<_>>();
    window
        .mutator
        .settings_store
        .set_read_only_mounts(&mounts)
        .unwrap();
    window.mutator.select_settings();
    window.settle_filesystem();
    window.draw();
    let surface = window.mutator.content_viewport().unwrap();
    let surface_notches = (surface.scrollbar.total - surface.scrollbar.visible)
        / i64::from(seeddesk_ui::appearance::metric(36))
        + 2;
    window.wheel(
        (
            f64::from(surface.viewport.x + 8),
            f64::from(surface.viewport.y + 8),
        ),
        surface_notches as i32,
    );
    let surface = window.mutator.content_viewport().unwrap();
    assert_eq!(
        surface.scrollbar.offset,
        surface.scrollbar.total - surface.scrollbar.visible
    );
    let initial = window.mutator.settings_layout_now();
    assert!(initial.capacity < mounts.len());
    let footer = initial.path_field;
    let bar = window
        .mutator
        .scrollbar(ScrollBand::SettingsGeneral)
        .unwrap();
    let notches =
        (bar.total - bar.visible).max(0) / i64::from(seeddesk_ui::appearance::metric(36)) + 2;
    let point = (
        f64::from(initial.viewport.x + 8),
        f64::from(initial.viewport.y + initial.viewport.height / 2),
    );
    window.wheel(point, notches as i32);
    let end = window.mutator.settings_layout_now();
    assert_eq!(end.path_field, footer);
    let last = end.absolute_remove_area(2);
    assert!(end.contains_control(last));
    assert_eq!(
        window
            .mutator
            .click_target((f64::from(last.x + 2), f64::from(last.y + 2))),
        Some(ClickTarget::SettingsRemoveMount(2))
    );
    window.click_area(last);
    window.settle_filesystem();
    assert_eq!(window.mutator.settings.mounts, mounts[..2]);
    let reset = window.mutator.settings_layout_now().scrollbar;
    let (top, thumb_height) = reset.thumb().unwrap();
    let held = (
        f64::from(reset.x + scrollbar_width() / 2),
        f64::from(reset.track_top + top + thumb_height / 2),
    );
    let first = (held.0, f64::from(reset.track_top));
    window.sweep(held, first);
    assert_eq!(window.mutator.settings.scroll, 0);
    assert_eq!(
        window.mutator.content_viewport().unwrap().scrollbar.offset,
        surface.scrollbar.offset
    );

    // 4. Storage track/thumb reaches both ends and removes the exact displayed location.
    window.resize(1280, 900);
    window.mutator.settings.page = SettingsPage::Storage;
    let locations = tempfile::tempdir().unwrap();
    for index in 0..14 {
        let base = locations.path().join(format!("storage-fixture-{index}"));
        fs::create_dir_all(&base).unwrap();
        window
            .mutator
            .settings_store
            .add_worktree_storage_base(&base)
            .unwrap();
    }
    window.mutator.refresh_storage_settings();
    window.settle_filesystem();
    window.draw();
    let bar = window
        .mutator
        .scrollbar(ScrollBand::SettingsStorage)
        .unwrap();
    let maximum = bar.total - bar.visible;
    assert!(maximum > 0 && bar.visible > 0);
    let x = f64::from(bar.x + scrollbar_width() / 2);
    let pages = (bar.total / bar.visible + 2) as usize;
    for _ in 0..pages {
        window.click((x, f64::from(bar.track_top + bar.track_height - 1)));
    }
    assert_eq!(
        window
            .mutator
            .scrollbar(ScrollBand::SettingsStorage)
            .unwrap()
            .offset,
        maximum
    );
    for end in [false, true] {
        let bar = window
            .mutator
            .scrollbar(ScrollBand::SettingsStorage)
            .unwrap();
        let (top, height) = bar.thumb().unwrap();
        let start = (x, f64::from(bar.track_top + top + height / 2));
        let finish = (
            x,
            f64::from(if end {
                bar.track_top + bar.track_height
            } else {
                bar.track_top
            }),
        );
        window.sweep(start, finish);
        window.draw();
        assert_eq!(
            window
                .mutator
                .scrollbar(ScrollBand::SettingsStorage)
                .unwrap()
                .offset,
            if end { maximum } else { 0 }
        );
    }
    let first = window.mutator.settings.storage_scroll;
    let base = window.mutator.settings.worktree_storage[first].base.clone();
    let before = window
        .mutator
        .settings_store
        .validated_worktree_storage_bases()
        .unwrap();
    assert!(before.contains(&base));
    let (_, _, remove) = window.mutator.widget_target_geometry(
        ClickTarget::SettingsRemoveStorage(first),
        (0.0, 0.0),
        1280,
        900,
    );
    assert_eq!(
        window.mutator.resolve_click_target(middle(remove)),
        Some(ClickTarget::SettingsRemoveStorage(first))
    );
    window.click_area(remove);
    window.settle_filesystem();
    let after = window
        .mutator
        .settings_store
        .validated_worktree_storage_bases()
        .unwrap();
    assert_eq!(
        after,
        before
            .into_iter()
            .filter(|candidate| candidate != &base)
            .collect::<Vec<_>>()
    );
}

#[test]
fn minimum_window_overflow_surface_and_header_controls() {
    seeddesk_test_seal::seal_test!();
    // 1. Wrapped notice & header at LARGEST text in 640x480 keeps Servers, Storage, and
    //    Merge Manager Stop controls reachable and non-overlapping.
    {
        let _restore =
            RestoreAppearance::with_text_size(seeddesk_ui::appearance::TextSize::LARGEST);
        let mut window = HeadlessMutator::open();
        window.focus();
        window.mutator.preferred_sidebar_width = 230;
        window.resize(640, 480);
        window.mutator.settings_open = true;
        window.mutator.settings.page = SettingsPage::Servers;
        window.mutator.settings.servers.reading = Some(crate::gate_runners::ServersReading {
            rows: (0..3)
                .map(|index| crate::gate_runners::ServerRow {
                    listed: crate::gate_runners::ListedServer::new(&format!("server-{index}")),
                    readiness: None,
                    details: crate::gate_runners::DetailsAnswer::NotYet,
                })
                .collect(),
            list_error: None,
        });
        window.mutator.notice = Some(crate::frontend::notice::Notice::raw(
            "The background read failed; your server configuration remains available. ".repeat(3),
        ));
        window.draw();
        window.advance(Duration::from_millis(500));
        window.mutator.advance_question_presentation();
        let viewport = window.mutator.content_viewport().unwrap();
        assert!(viewport.scrollbar.thumb().is_some());
        assert!(window.mutator.scrollbar(ScrollBand::SettingsPage).is_none());
        let page_scroll = window.mutator.settings.page_scroll;
        window.mutator.scroll_settings_page(36);
        assert_eq!(window.mutator.settings.page_scroll, page_scroll);

        let notches = (viewport.scrollbar.total - viewport.scrollbar.visible)
            / i64::from(seeddesk_ui::appearance::metric(36))
            + 2;
        window.wheel(
            (
                f64::from(viewport.viewport.x + 10),
                f64::from(viewport.viewport.y + 10),
            ),
            notches as i32,
        );
        let at_end = window.mutator.content_viewport().unwrap().scrollbar;
        assert_eq!(at_end.offset, at_end.total - at_end.visible);
        let wanted = window
            .mutator
            .content_surface_controls()
            .into_iter()
            .map(|control| control.target)
            .collect::<Vec<_>>();
        assert!(wanted.contains(&ClickTarget::SettingsServer(
            crate::ServerControl::AliasField
        )));
        window.press_key(Keysym::F6, None);
        let count = window.mutator.ring_controls().len();
        let mut seen = Vec::new();
        for _ in 0..=count {
            if let Some(control) = window
                .mutator
                .key_ring
                .as_ref()
                .and_then(|ring| ring.control.as_ref())
            {
                if wanted.contains(&control.target) {
                    let viewport = window.mutator.content_viewport().unwrap();
                    assert!(viewport.whole(control.area));
                    let point = middle(control.area);
                    assert_eq!(
                        window.mutator.resolve_click_target(point),
                        Some(control.target)
                    );
                    let payload = window.mutator.widget_inspection_payload(point);
                    assert!(payload
                        .nodes
                        .last()
                        .is_some_and(|node| node.interactive && node.role != "window"));
                    for other in window.mutator.content_surface_controls() {
                        if other.target != control.target && viewport.whole(other.area) {
                            let apart = control.area.x + control.area.width <= other.area.x
                                || other.area.x + other.area.width <= control.area.x
                                || control.area.y + control.area.height <= other.area.y
                                || other.area.y + other.area.height <= control.area.y;
                            assert!(apart, "{:?} overlaps {:?}", control.target, other.target);
                        }
                    }
                    seen.push(control.target);
                }
            }
            window.press_key(Keysym::Tab, None);
        }
        for target in wanted {
            assert!(seen.contains(&target), "{target:?} was never focused");
        }
        window.press_key(Keysym::Escape, None);
        window
            .mutator
            .reveal_content_surface_control(ClickTarget::SettingsServer(
                crate::ServerControl::AliasField,
            ));
        let field = window.mutator.servers_layout_now().path_field;
        window.click_area(field);
        window.type_text("retained-alias");
        assert_eq!(
            window.mutator.settings.servers.alias_editor.text(),
            "retained-alias"
        );

        let locations = tempfile::tempdir().unwrap();
        let removed = locations.path().join("removed-storage");
        let retained = locations.path().join("retained-storage");
        for base in [&removed, &retained] {
            fs::create_dir_all(base).unwrap();
            window
                .mutator
                .settings_store
                .add_worktree_storage_base(base)
                .unwrap();
        }
        window.mutator.settings.page = SettingsPage::Storage;
        window.mutator.settings.page_scroll = i32::MAX;
        window.mutator.content_surface_scroll = 0;
        window.mutator.refresh_storage_settings();
        window.settle_filesystem();
        window.draw();
        let inner = window.mutator.settings_page_layout_now().scrollbar.unwrap();
        assert_eq!(inner.total, inner.visible);
        assert_eq!(inner.offset, 0);
        let index = window
            .mutator
            .settings
            .worktree_storage
            .iter()
            .position(|location| location.base == removed)
            .unwrap();
        let target = ClickTarget::SettingsRemoveStorage(index);
        window.mutator.reveal_content_surface_control(target);
        window.draw();
        window.advance(Duration::from_millis(500));
        window.mutator.advance_question_presentation();
        let area = window
            .mutator
            .widget_target_geometry(target, (0.0, 0.0), 640, 480)
            .2;
        assert!(window.mutator.content_viewport().unwrap().whole(area));
        let centre = middle(area);
        assert_eq!(window.mutator.resolve_click_target(centre), Some(target));
        let before = window
            .mutator
            .settings_store
            .validated_worktree_storage_bases()
            .unwrap();
        window.click(centre);
        window.settle_filesystem();
        let after = window
            .mutator
            .settings_store
            .validated_worktree_storage_bases()
            .unwrap();
        assert_eq!(
            after,
            before
                .into_iter()
                .filter(|base| base != &removed)
                .collect::<Vec<_>>()
        );

        window.mutator.select_merge_manager();
        // The narrow header leaves the manager page room for its controls,
        // so a long notice is what still overflows it at this size.
        window.mutator.notice = Some(crate::frontend::notice::Notice::raw(
            "The background read failed; your server configuration remains available. ".repeat(6),
        ));
        window
            .mutator
            .merge_manager_model
            .apply_snapshot(&test_manager_snapshot(ManagerPhase::Validating {
                oid: "a".repeat(40),
                attempt: 1,
                started_unix_ms: 0,
                output_path: PathBuf::from("/test/validation.log"),
                failures_since_merge: 0,
            }));
        window.draw();
        assert!(window
            .mutator
            .content_viewport()
            .unwrap()
            .scrollbar
            .thumb()
            .is_some());
        window.press_key(Keysym::F6, None);
        let count = window.mutator.ring_controls().len();
        let mut reached = false;
        for _ in 0..=count {
            if let Some(control) = window
                .mutator
                .key_ring
                .as_ref()
                .and_then(|ring| ring.control.as_ref())
            {
                if control.target == ClickTarget::StopManagerValidation {
                    assert!(window
                        .mutator
                        .content_viewport()
                        .unwrap()
                        .whole(control.area));
                    assert_eq!(
                        window.mutator.resolve_click_target(middle(control.area)),
                        Some(control.target)
                    );
                    reached = true;
                }
            }
            window.press_key(Keysym::Tab, None);
        }
        assert!(reached);

        window.resize(1800, 1000);
        assert!(window.mutator.content_viewport().is_none());
        assert_eq!(window.mutator.content_page_height(), 1000);
        assert_eq!(
            window.mutator.content_top(),
            conversation_top(
                &window.mutator.font,
                window.mutator.notice.as_deref(),
                window.mutator.sidebar_width,
                1800
            )
        );
    }

    // 2. Worktree link geometry, keyboard reachability, and wrapped header captions.
    {
        let _restore = RestoreAppearance::with_default();
        let mut window = HeadlessMutator::open();
        let identity = "00000000000000000000000000000400";
        let index = window.store_chat(identity);
        window.mutator.select_chat(index);
        window.focus();
        let mut written = Vec::new();
        for (width, wraps) in [(980, true), (2000, false)] {
            window.resize(width, 800);
            window.mutator.sidebar_width = 230;
            let layout = crate::HeaderLayout::new(230, width);
            assert_eq!(layout.controls[0].y != layout.controls[7].y, wraps);
            let before = written.len();
            window
                .mutator
                .publish_worktree_link_geometry(|line| written.push(line));
            assert_eq!(written.len(), before + 1);
            let (_, _, area) = window.mutator.widget_target_geometry(
                ClickTarget::OpenWorktree,
                (0.0, 0.0),
                width as i32,
                800,
            );
            assert_eq!(
                written.last().unwrap(),
                &format!(
                    "mutator_worktree_link chat={identity} rect={},{},{},{}\n",
                    area.x, area.y, area.width, area.height
                )
            );
            for pos in [
                (area.x + 1, area.y + 1),
                (area.x + area.width / 2, area.y + area.height / 2),
                (area.x + area.width - 1, area.y + area.height - 1),
            ] {
                assert_eq!(
                    window
                        .mutator
                        .resolve_click_target((f64::from(pos.0), f64::from(pos.1))),
                    Some(ClickTarget::OpenWorktree)
                );
            }
            window
                .mutator
                .publish_worktree_link_geometry(|_| panic!("unchanged layout"));
            window.draw();
            window
                .mutator
                .publish_worktree_link_geometry(|_| panic!("same geometry"));
        }
        window.mutator.settings_open = true;
        window
            .mutator
            .publish_worktree_link_geometry(|_| panic!("hidden link"));
        window.mutator.settings_open = false;
        window
            .mutator
            .publish_worktree_link_geometry(|_| panic!("revealed same link"));

        // Worktree link stays in keyboard ring without a candidate.
        window.resize(1280, 800);
        window.mutator.sidebar_width = 230;
        window.draw();
        let (_, _, area) =
            window
                .mutator
                .widget_target_geometry(ClickTarget::OpenWorktree, (0.0, 0.0), 1280, 800);
        assert!(area.width > 0);
        assert!(area.y > header_action_area(230, 1280).y + header_action_area(230, 1280).height);
        window.press_key(Keysym::F6, None);
        let count = window.mutator.ring_controls().len();
        let mut reached = false;
        for _ in 0..=count {
            reached |= window
                .mutator
                .key_ring
                .as_ref()
                .and_then(|ring| ring.control.as_ref())
                .is_some_and(|control| control.target == ClickTarget::OpenWorktree);
            window.press_key(Keysym::Tab, None);
        }
        assert!(reached);
        window.press_key(Keysym::Escape, None);

        let other = "00000000000000000000000000000401";
        let other_idx = window.store_chat(other);
        window.mutator.select_chat(other_idx);
        let before = written.len();
        window
            .mutator
            .publish_worktree_link_geometry(|line| written.push(line));
        assert_eq!(written.len(), before + 1);
        assert!(written.last().unwrap().contains(&format!("chat={other} ")));

        // Wrapped header captions draw inside the information band below control slots.
        window
            .mutator
            .merge_manager_model
            .say("Checking the current candidate");
        for (width, height) in [(980, 720), (1280, 800)] {
            window.resize(width, height);
            window.mutator.preferred_sidebar_width = 230;
            window.mutator.sidebar_width = 230;
            let layout = crate::HeaderLayout::new(230, width);
            let top = layout.information_top.unwrap();
            let band = Area {
                x: 258,
                y: top,
                width: width as i32 - 286,
                height: layout.bottom - top,
            };
            for manager in [false, true] {
                window.mutator.manager_open = manager;
                window.mutator.settings_open = !manager;
                window.mutator.frames.invalidate();
                window.draw();
                let text = window
                    .window_frame()
                    .bounds(Some(band), |color| {
                        crate::frontend::headless::colors_match(color, Color(172, 177, 191), 3)
                    })
                    .expect("caption draws non-empty text");
                assert!(text.x >= band.x && text.x + text.width <= band.x + band.width);
                assert!(text.y >= top && text.y + text.height <= layout.bottom);
                for slot in layout.controls {
                    assert!(text.y >= slot.y + slot.height);
                }
            }
        }
    }

    // 3. Minimum 640x480 window keeps reserved Settings/VM/Point-at targets stationary when Try appears.
    for size in [
        seeddesk_ui::appearance::TextSize::default(),
        seeddesk_ui::appearance::TextSize::LARGEST,
    ] {
        let _restore = RestoreAppearance::with_text_size(size);
        let mut window = HeadlessMutator::open();
        let index = window.store_chat("00000000000000000000000000000402");
        window.mutator.select_chat(index);
        window.attach_host(index);
        window.focus();
        window.mutator.preferred_sidebar_width = 280;
        window.resize(640, 480);
        window.mutator.chats[index].shared.vm = Some(VmStatusWire {
            phase: "idle".to_owned(),
            detail: None,
            revision_oid: None,
            incarnation: None,
            accepted: false,
            profile: None,
            grant_available: false,
            release_available: true,
            failure: None,
            archived: false,
        });
        window.draw();
        let targets = [
            ClickTarget::ChatSettings,
            ClickTarget::VmControl,
            ClickTarget::PointAtWidget,
        ];
        let before = targets.map(|t| {
            window
                .mutator
                .widget_target_geometry(t, (0.0, 0.0), 640, 480)
                .2
        });
        window.mutator.chats[index].shared.candidate_action = Some(CandidateAction::Try);
        window.draw();
        assert_eq!(
            targets.map(|t| window
                .mutator
                .widget_target_geometry(t, (0.0, 0.0), 640, 480)
                .2),
            before
        );
        // The minimum window's header keeps them in the panel its compact
        // control opens.
        if let Some(toggle) = window.mutator.header_toggle_area_now() {
            window.click_area(toggle);
            assert!(window.mutator.header_panel_shown());
        }
        for target in [
            ClickTarget::Candidate(CandidateAction::Try),
            ClickTarget::VmControl,
        ] {
            window.mutator.reveal_question_upper_target(target);
            window.draw();
            let (_, _, area) = window
                .mutator
                .widget_target_geometry(target, (0.0, 0.0), 640, 480);
            assert!(area.x >= window.mutator.sidebar_width && area.x + area.width <= 640);
            assert!(area.y >= 0 && area.y + area.height <= 480);
            assert_eq!(
                window.mutator.resolve_click_target(middle(area)),
                Some(target)
            );
        }
    }
}

#[test]
fn archive_explanation_scrolls_without_moving_or_activating_the_underlying_chat() {
    seeddesk_test_seal::seal_test!();
    let _restore = RestoreAppearance::with_text_size(seeddesk_ui::appearance::TextSize::LARGEST);
    let mut window = HeadlessMutator::open();
    let index = window.store_started_chat("00000000000000000000000000000404", "Keep all this work");
    for number in 0..40 {
        window.store_chat(&format!("{:032x}", 0x500 + number));
    }
    for number in 0..40 {
        window.mutator.chats[index].chat.messages.push(test_message(
            Speaker::Agent,
            format!(
                "Retained transcript message {number}\n{}",
                "Readable history line\n".repeat(12)
            ),
        ));
    }
    window.mutator.select_chat(index);
    window.focus();
    window.resize(640, 480);
    window.mutator.scroll_question_upper(i32::MAX);
    window.draw();
    let entry = &window.mutator.chats[index];
    let history = layout_transcript(
        &window.mutator.font,
        &entry.chat,
        window.mutator.sidebar_width,
        window.mutator.transcript_width(),
        window.mutator.question_transcript_height(),
        window.mutator.transcript_top(),
        false,
        chat_background_tasks_block(entry),
        window.mutator.field_rows(),
        window.mutator.scale,
    );
    let maximum_history = history.maximum_scroll();
    assert!(maximum_history > history.band_bottom - history.band_top);
    window.mutator.chats[index].chat.scroll =
        history.scrolled(TranscriptScroll::Newest, -maximum_history / 2);
    window.mutator.scroll_sidebar(5);
    assert!(window.mutator.sidebar_first_visible > 0);
    window.mutator.window_question = Some(WindowQuestion::Archive(ArchiveConfirmation {
        scroll: 0,
        chats: vec![crate::ConcernedChat {
            chat: window.mutator.chats[index].identity().to_owned(),
            title: "Captured chat".to_owned(),
            keeps_worktree: false,
            concerns: vec![
                ArchiveConcern::Working,
                ArchiveConcern::Building,
                ArchiveConcern::Uncommitted,
                ArchiveConcern::Conflict,
                ArchiveConcern::Unaccepted,
            ],
        }],
    }));
    window.draw();
    let transcript = window.mutator.chats[index].chat.scroll;
    let sidebar = window.mutator.sidebar_first_visible;
    let bar = window
        .mutator
        .scrollbar(ScrollBand::WindowQuestion)
        .unwrap();
    let maximum = (bar.total - bar.visible).max(0);
    assert!(maximum > 0);
    let layout = archive_confirmation_layout(
        &window.mutator.font,
        window.mutator.window_question.as_ref().unwrap(),
        640,
        480,
    );
    let transcript_band = window.mutator.question_screen_area(Area {
        x: window.mutator.sidebar_width,
        y: history.band_top,
        width: window.mutator.transcript_width() - window.mutator.sidebar_width,
        height: history.band_bottom - history.band_top,
    });
    let transcript_point = (
        f64::from((layout.card.x + layout.card.width + window.mutator.transcript_width()) / 2),
        f64::from(transcript_band.y + transcript_band.height / 2),
    );
    for point in [(8.0, 250.0), transcript_point] {
        assert!(!layout.card.contains(point.0, point.1));
        let before = window.mutator.window_question.as_ref().unwrap().scroll();
        window.wheel(point, 1);
        assert!(window.mutator.window_question.as_ref().unwrap().scroll() > before);
        assert_eq!(window.mutator.chats[index].chat.scroll, transcript);
        assert_eq!(window.mutator.sidebar_first_visible, sidebar);
    }
    let offset = |window: &HeadlessMutator| {
        window
            .mutator
            .scrollbar(ScrollBand::WindowQuestion)
            .unwrap()
            .offset
    };
    window.press_key(Keysym::Home, None);
    assert_eq!(offset(&window), 0);
    window.press_key(Keysym::Page_Down, None);
    assert!(offset(&window) > 0);
    window.press_key(Keysym::End, None);
    assert_eq!(offset(&window), maximum);
    window.press_key(Keysym::Home, None);
    let bar = window
        .mutator
        .scrollbar(ScrollBand::WindowQuestion)
        .unwrap();
    let (top, height) = bar.thumb().unwrap();
    let start = (
        f64::from(bar.x + scrollbar_width() / 2),
        f64::from(bar.track_top + top + height / 2),
    );
    let end = (start.0, f64::from(bar.track_top + bar.track_height));
    window.sweep(start, end);
    assert_eq!(offset(&window), maximum);
    window.click_area(layout.body);
    assert!(window.mutator.window_question.is_some());
    assert!(!window.mutator.chats[index].chat.archived);
    assert_eq!(window.mutator.chats[index].chat.scroll, transcript);
    assert_eq!(window.mutator.sidebar_first_visible, sidebar);
}
