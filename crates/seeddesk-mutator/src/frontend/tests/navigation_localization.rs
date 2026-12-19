use super::*;
use crate::frontend::headless::HeadlessMutator;
use seeddesk_locale::{presentation::with_preferences, Language, Preferences, Region};

fn profile(language: Language, region: Region) -> Preferences {
    Preferences {
        language,
        region: Some(region),
        ..Preferences::default()
    }
}

fn open_selected_started_chat(
    identity: &str,
    opening: &str,
    focus: bool,
) -> (HeadlessMutator, usize) {
    let mut window = HeadlessMutator::open();
    let index = window.store_started_chat(identity, opening);
    window.mutator.select_chat(index);
    if focus {
        window.focus();
    }
    (window, index)
}

#[test]
fn live_german_navigation_keeps_menu_actions_drafts_selections_and_transcript_bytes() {
    seeddesk_test_seal::seal_test!();
    with_preferences(&profile(Language::English, Region::Germany), || {
        let identity = "000000000000000000000000000001de";
        let opening = "Settings /tmp/Änderungen.txt {count} Try this version\nעברית 日本語";
        let (mut window, index) = open_selected_started_chat(identity, opening, true);
        let draft = "My draft: Changes {voice} C:\\Files\\Ä.txt 日本語";
        window.type_text(draft);
        window.mutator.chats[index].chat.input.select_all();
        let selection = window.mutator.chats[index].chat.input.selection();
        let caret = window.mutator.chats[index].chat.input.caret();
        let log = window.mutator.chat_store.log_path(identity);
        let before = std::fs::read(&log).unwrap();
        let messages = window.mutator.chats[index].chat.messages.clone();
        let english = window.window_menu_declarations();
        assert!(english
            .last()
            .unwrap()
            .iter()
            .any(|(_, label)| label == "Archived chats"));

        with_preferences(&profile(Language::German, Region::UnitedStates), || {
            window.mutator.locale_changed();
            window.draw();
            let declarations = window.window_menu_declarations();
            let german = declarations.last().unwrap();
            assert!(german.contains(&(3, "Archivierte Chats".to_owned())));
            assert!(german.contains(&(4, "Einstellungen".to_owned())));
            assert_eq!(
                english
                    .last()
                    .unwrap()
                    .iter()
                    .map(|(tag, _)| tag)
                    .collect::<Vec<_>>(),
                german.iter().map(|(tag, _)| tag).collect::<Vec<_>>()
            );
            assert_eq!(CandidateAction::Try.label(), "Diese Version ausprobieren");
            assert_eq!(
                RestartControlState::ConfirmingWithBuild.label(),
                "Erstellung und Neustart bestätigen"
            );

            window.pick_window_menu(WindowMenuEntry::SwitchChatList);
            assert!(window.mutator.archive_open);
            window.pick_window_menu(WindowMenuEntry::SwitchChatList);
            assert!(!window.mutator.archive_open);
            assert_eq!(window.mutator.active_chat, Some(index));
            let chat = &window.mutator.chats[index].chat;
            assert_eq!(chat.input.text().as_bytes(), draft.as_bytes());
            assert_eq!(chat.input.selection(), selection);
            assert_eq!(chat.input.caret(), caret);
            assert_eq!(chat.messages, messages);
            assert_eq!(std::fs::read(&log).unwrap(), before);
            window.keep_frame("german-navigation");
        });
        window.mutator.locale_changed();
        assert_eq!(CandidateAction::Try.label(), "Try this version");
        assert_eq!(window.mutator.chats[index].chat.input.text(), draft);
    });
}

#[test]
fn german_header_labels_fit_and_keep_their_typed_action_targets() {
    seeddesk_test_seal::seal_test!();
    with_preferences(&profile(Language::German, Region::Germany), || {
        let (mut window, _) = open_selected_started_chat(
            "000000000000000000000000000001e0",
            "Point at this chat",
            true,
        );
        for (width, height) in [(1280, 900), (900, 900), (720, 900)] {
            window.resize(width, height);
            window.mutator.locale_changed();
            let sidebar = window.mutator.sidebar_width;
            let layout = crate::HeaderLayout::new(sidebar, width);
            for (index, area) in layout.controls.iter().enumerate() {
                assert!(area.x >= sidebar && area.x + area.width <= width as i32);
                for other in &layout.controls[index + 1..] {
                    assert!(
                        area.x + area.width <= other.x
                            || other.x + other.width <= area.x
                            || area.y + area.height <= other.y
                            || other.y + other.height <= area.y
                    );
                }
            }
            let area = layout.controls[0];
            let center = middle(area);
            for action in [
                CandidateAction::Try,
                CandidateAction::Approve,
                CandidateAction::MergeDocumentation,
                CandidateAction::MergeUnreviewed,
                CandidateAction::UseAsMergeRepair,
                CandidateAction::CancelMerge,
            ] {
                assert_eq!(
                    candidate_control_target(&layout, center, Some(action), false),
                    Some(ClickTarget::Candidate(action))
                );
            }
            let (label, _, _) = window.mutator.widget_target_geometry(
                ClickTarget::PointAtWidget,
                center,
                width as i32,
                height as i32,
            );
            assert_eq!(label, "Element zeigen…");
            window.draw();
            assert!(window.mutator.last_render_error.is_none());
        }
        assert!(window.mutator.widget_pick.is_none());
        window.press_trigger();
        assert!(
            window.mutator.widget_pick.is_some(),
            "German Point at control keeps its real desktop press trigger"
        );
    });
}

#[test]
fn german_search_and_owned_status_keep_opaque_query_and_failure_bytes() {
    seeddesk_test_seal::seal_test!();
    with_preferences(&profile(Language::German, Region::UnitedStates), || {
        let (mut window, _) = open_selected_started_chat(
            "000000000000000000000000000001df",
            "Query {count} Changes",
            true,
        );
        window.ctrl_shift_key(Keysym::F, true);
        window.type_text("Settings {count}");
        let panel = window.mutator.chat_search.as_ref().unwrap();
        assert_eq!(panel.query.text(), "Settings {count}");
        assert_eq!(ChatSearchScope::Archived.label(), "Archiviert");
        assert_eq!(
            ChatSearchOrder::MostMatches.label(),
            "Meiste Treffer zuerst"
        );
        let query_before = panel.query.text().to_owned();
        window.mutator.locale_changed();
        assert_eq!(
            window.mutator.chat_search.as_ref().unwrap().query.text(),
            query_before
        );

        let detail = "Host output: Settings {voice} /tmp/Ä.txt 日本語\n".repeat(300);
        let status = hosted_chat_status_text(
            ChatAgent::Single {
                model: AgentModel::ALL[0],
            },
            &ChatStatus::Failed(detail.clone()),
            "External model",
            0,
            0,
        );
        assert_eq!(status, format!("External model wurde beendet: {detail}"));
        let retry = hosted_chat_status_text(
            ChatAgent::Single {
                model: AgentModel::ALL[0],
            },
            &ChatStatus::TransportProblem(detail.clone()),
            "External model",
            0,
            0,
        );
        assert_eq!(retry, format!("{detail}; Neuer Versuch läuft…"));
        assert_eq!(
            hosted_chat_status_text(
                ChatAgent::Single {
                    model: AgentModel::ALL[0]
                },
                &ChatStatus::Ready,
                "External model",
                0,
                2
            ),
            "Für External model arbeiten 2 weitere Agenten…"
        );
    });
}

#[test]
fn german_local_state_readouts_preserve_host_status_and_error_suffixes() {
    seeddesk_test_seal::seal_test!();
    with_preferences(&profile(Language::German, Region::Germany), || {
        let mut window = HeadlessMutator::open();
        let index = window.store_chat("000000000000000000000000000001e0");
        let host_detail = "raw host: {voice} Settings /tmp/Ä.txt 日本語\n".repeat(300);
        let status = live_liveness(&host_detail, false).status_line().0;
        assert_eq!(status, format!("Verbunden · {host_detail}"));
        let creation = SharedLiveness::NewChatFailed {
            problem: host_detail.clone(),
        }
        .status_line()
        .0;
        assert_eq!(creation, format!("Der Chat konnte nicht erstellt werden · {host_detail} · Drücken Sie Enter für einen neuen Versuch"));
        window.mutator.chats[index].shared.host_start_pending = true;
        assert_eq!(
            window.mutator.chats[index].status_line(now_unix_ms()).0,
            "Dieser Chat wird gestartet · der private Arbeitsbereich wird vorbereitet"
        );
        window.mutator.chats[index].shared.host_start_pending = false;
        assert_eq!(
            window.mutator.chats[index].status_line(now_unix_ms()).0,
            "Bereit · senden Sie eine Nachricht"
        );
    });
}

#[test]
fn live_language_change_refreshes_keyboard_ring_label_without_moving_its_target_or_draft() {
    seeddesk_test_seal::seal_test!();
    with_preferences(&profile(Language::English, Region::Germany), || {
        let (mut window, index) = open_selected_started_chat(
            "000000000000000000000000000001e1",
            "Settings {voice}",
            true,
        );
        window.type_text("Keep this selection: Änderungen {count}");
        window.mutator.chats[index].chat.input.select_all();
        let selected = window.mutator.chats[index].chat.input.selection();
        window.press_key(Keysym::F6, None);
        walk_ring_to(&mut window, ClickTarget::PointAtWidget);
        let before = window.mutator.key_ring.clone().unwrap();
        assert_eq!(
            before.control.as_ref().unwrap().target,
            ClickTarget::PointAtWidget
        );
        assert_eq!(before.control.as_ref().unwrap().label, "Point at...");
        with_preferences(&profile(Language::German, Region::Germany), || {
            window.mutator.locale_changed();
            let ring = window.mutator.key_ring.as_ref().unwrap();
            let control = ring.control.as_ref().unwrap();
            assert_eq!(control.target, before.control.as_ref().unwrap().target);
            assert_eq!(control.label, "Element zeigen…");
            assert_eq!(ring.hold, before.hold);
            assert_eq!(ring.filled, before.filled);
            assert_eq!(window.mutator.chats[index].chat.input.selection(), selected);
            assert_eq!(
                window.mutator.chats[index].chat.input.text(),
                "Keep this selection: Änderungen {count}"
            );
            let current = window
                .mutator
                .ring_controls()
                .into_iter()
                .find(|item| item.target == control.target)
                .unwrap();
            assert_eq!(control.area, current.area);
        });
    });
}

#[test]
fn live_owned_notice_refresh_preserves_opaque_detail_and_raw_overwrite_identity() {
    seeddesk_test_seal::seal_test!();
    with_preferences(&profile(Language::English, Region::Germany), || {
        let mut window = HeadlessMutator::open();
        let opaque = "host detail: Settings /tmp/Ä {count} 日本語\n".repeat(600);
        assert!(opaque.len() > 16_384);
        let message = seeddesk_locale::messages::OwnedMessage::new(
            &crate::localization::CATALOG,
            "notice.chat_required",
            &[],
            None,
        );
        window
            .mutator
            .set_owned_notice_with_detail(message.clone(), opaque.clone())
            .unwrap();
        let bounded_factory = crate::frontend::notice::Notice::navigation_detail(
            "notice.chat_required",
            opaque.clone(),
        );
        assert!(bounded_factory.is_owned_message(&message));
        assert!(bounded_factory.ends_with(&opaque));
        let english = window.mutator.notice.as_deref().unwrap().to_owned();
        let retained = window.mutator.notice.as_ref().unwrap();
        assert!(retained.is_owned_message(&message));
        assert!(
            retained.retained_bytes() >= english.len() + opaque.len() + message.retained_bytes()
        );
        with_preferences(&profile(Language::German, Region::UnitedStates), || {
            window.mutator.locale_changed();
            assert!(window
                .mutator
                .notice
                .as_ref()
                .unwrap()
                .is_owned_message(&message));
            let german = window.mutator.notice.as_deref().unwrap();
            assert_eq!(
                german,
                format!("Öffnen Sie einen Chat, bevor Sie Diagnosedaten anhängen.: {opaque}")
            );
            assert_eq!(
                german
                    .strip_prefix("Öffnen Sie einen Chat, bevor Sie Diagnosedaten anhängen.: ")
                    .unwrap()
                    .as_bytes(),
                opaque.as_bytes()
            );
            window.draw();
        });
        // Explicit Raw replaces the descriptor even when its text is identical.
        window.mutator.set_raw_notice(english.clone());
        assert!(!window
            .mutator
            .notice
            .as_ref()
            .unwrap()
            .is_owned_message(&message));
        with_preferences(&profile(Language::German, Region::Germany), || {
            window.mutator.locale_changed();
            assert_eq!(window.mutator.notice.as_deref(), Some(english.as_str()));
        });
        window.mutator.set_owned_notice(message).unwrap();
        let before = window.mutator.notice.clone();
        let invalid = seeddesk_locale::messages::OwnedMessage::new(
            &crate::localization::CATALOG,
            "missing-notice-key",
            &[],
            None,
        );
        assert!(window.mutator.set_owned_notice(invalid).is_err());
        assert_eq!(window.mutator.notice, before);
        window.mutator.notice = None;
        with_preferences(&profile(Language::German, Region::Germany), || {
            window.mutator.locale_changed();
            assert!(window.mutator.notice.is_none());
        });
        let path = "/worktrees/Settings-{path}-Ä日本語/".repeat(600);
        let heading = seeddesk_locale::messages::OwnedMessage::new(
            &crate::localization::CATALOG,
            "notice.repair_chat_missing",
            &[],
            None,
        );
        window
            .mutator
            .set_owned_notice_with_detail(heading, path.clone())
            .unwrap();
        with_preferences(&profile(Language::German, Region::Germany), || {
            window.mutator.locale_changed();
            let caption = "Der Reparaturchat ist in diesem Fenster nicht geladen. Sein Arbeitsbaum bleibt unter diesem Pfad: ";
            assert_eq!(
                window
                    .mutator
                    .notice
                    .as_deref()
                    .unwrap()
                    .strip_prefix(caption)
                    .unwrap()
                    .as_bytes(),
                path.as_bytes()
            );
        });
    });
}

#[test]
fn seeded_navigation_and_pending_progress_adopt_a_decoded_read_without_requeueing() {
    seeddesk_test_seal::seal_test!();
    with_preferences(&profile(Language::English, Region::Germany), || {
        let mut window = HeadlessMutator::open();
        assert_eq!(CandidateAction::Try.label(), "Try this version");
        window.settle_filesystem();
        let executor = window.take_disk_queue();
        let key = "localization-stable-save";
        window
            .mutator
            .filesystem(
                key.to_owned(),
                crate::frontend::filesystem::ProgressLabel::navigation("progress.Saving…"),
                || (),
                |_, ()| {},
            )
            .unwrap();
        window.advance(Duration::from_millis(500));
        window.mutator.poll_filesystem();
        assert_eq!(window.mutator.workers.filesystem.label(), Some("Saving…"));
        let reply = seeddesk_locale::Reply::Preferences {
            version: 1,
            preferences: profile(Language::German, Region::UnitedStates),
        };
        let bytes = serde_json::to_vec(&reply).unwrap();
        let read = seeddesk_locale::presentation::decode_preferences(&bytes).unwrap();
        with_preferences(&read, || {
            window.mutator.locale_changed();
            assert_eq!(CandidateAction::Try.label(), "Diese Version ausprobieren");
            assert_eq!(
                window.mutator.workers.filesystem.label(),
                Some("Wird gespeichert …")
            );
            assert!(window.mutator.workers.filesystem.pending(key));
            window.draw();
            let completion = executor
                .execute_next()
                .expect("the original transaction remains queued");
            assert_eq!(completion.0, key);
            executor.deliver(completion);
            window.mutator.poll_filesystem();
            assert!(!window.mutator.workers.filesystem.pending(key));
        });
    });
}

#[test]
fn navigation_catalog_validation_covers_all_owned_notices_and_progress_templates() {
    crate::localization::CATALOG.validate().unwrap();
}

#[test]
fn german_header_keeps_oversized_opaque_branch_values_without_formatter_panics() {
    seeddesk_test_seal::seal_test!();
    with_preferences(&profile(Language::German, Region::Germany), || {
        let (mut window, index) = open_selected_started_chat(
            "000000000000000000000000000001e0",
            "Raw branch names",
            false,
        );
        let branch = "feature/Settings-{count}-Ä日本語/".repeat(600);
        let base = "external/main-{base_branch}/".repeat(600);
        window.mutator.chats[index].shared.branch = branch.clone();
        window.mutator.chats[index].shared.base_branch = base.clone();
        window.mutator.chats[index].shared.worktree_open = true;
        window.mutator.locale_changed();
        window.draw();
        assert!(window.mutator.last_render_error.is_none());
        assert_eq!(
            window.mutator.chats[index].shared.branch.as_bytes(),
            branch.as_bytes()
        );
        assert_eq!(
            window.mutator.chats[index].shared.base_branch.as_bytes(),
            base.as_bytes()
        );
    });
}

#[test]
fn stopped_search_refreshes_its_owned_guidance_without_changing_the_query() {
    seeddesk_test_seal::seal_test!();
    with_preferences(&profile(Language::English, Region::Germany), || {
        let mut window = HeadlessMutator::open();
        let mut panel = crate::ChatSearchPanel::new(
            "Settings {count}",
            ChatSearchScope::Every,
            ChatSearchOrder::MostMatches,
        );
        panel.stopped = Some(crate::chat_search_stopped_notice());
        window.mutator.chat_search = Some(panel);
        assert_eq!(
            window
                .mutator
                .chat_search
                .as_ref()
                .unwrap()
                .stopped
                .as_deref(),
            Some(crate::CHAT_SEARCH_STOPPED)
        );
        with_preferences(&profile(Language::German, Region::UnitedStates), || {
            window.mutator.locale_changed();
            let panel = window.mutator.chat_search.as_ref().unwrap();
            assert_eq!(panel.stopped.as_deref(), Some("Die Suche wurde unerwartet beendet. Schließen Sie diesen Bereich mit der Escape-Taste und drücken Sie Strg+Umschalt+F, um erneut zu suchen."));
            assert_eq!(panel.query.text(), "Settings {count}");
            window.draw();
            assert!(window.mutator.last_render_error.is_none());
        });
    });
}

#[test]
fn recovered_video_notice_changes_language_without_rewriting_saved_or_visible_drafts() {
    seeddesk_test_seal::seal_test!();
    for count in [1_u32, 2] {
        with_preferences(&profile(Language::English, Region::Germany), || {
            let identity = "000000000000000000000000000002de";
            let (mut window, index) =
                open_selected_started_chat(identity, "Opening {count} Settings 日本語", false);
            let store = window.mutator.chat_store.clone();
            let frontend = window.mutator.draft_checkpoint.frontend.clone();
            let directory = store.attachment_directory(identity).unwrap();
            let mut text = "My draft: Changes 日本語".to_owned();
            let mut pictures = Vec::new();
            let mut paths = Vec::new();
            for video in 0..count {
                let mark = char::from_u32(PICTURE_MARK_FIRST + video).unwrap();
                let leaf = format!("Settings-Save-Video-{video}.mp4");
                let path = directory.join(&leaf);
                seeddesk_atomic_file::write(&path, b"video bytes {count} Settings").unwrap();
                text.push(mark);
                paths.push(path);
                let mut picture = draft_picture(mark);
                picture.leaf = Some(leaf);
                pictures.push(picture);
            }
            let mut saved = durable_test_draft(&text, text.len(), 0);
            saved.pictures = pictures;
            let checkpoint = draft_checkpoint_with(&frontend, None, [(identity, saved)]);
            replace_frontend_draft_file(&store, 0, &checkpoint).unwrap();
            let saved_path = frontend_draft_path(&store, &frontend).unwrap();
            let saved_bytes = std::fs::read(&saved_path).unwrap();
            let log_path = store.log_path(identity);
            let log_bytes = std::fs::read(&log_path).unwrap();
            let restored = restore_frontend_drafts(&store, &frontend, &test_font(), |_| {
                anyhow::bail!("opaque decoder error {{count}} Settings 日本語");
            })
            .unwrap();
            window.mutator.draft_checkpoint = restored.checkpoint;
            window.mutator.restored_drafts = restored.chats;
            window.mutator.set_raw_notice("an unrelated failure");
            window.mutator.apply_restored_drafts();
            let visible = window.mutator.chats[index].chat.input.text().to_owned();
            let caret = window.mutator.chats[index].chat.input.caret();
            let selection = window.mutator.chats[index].chat.input.selection();
            for path in &paths {
                assert!(visible.contains(path.to_str().unwrap()));
            }
            let english_prefix = if count == 1 {
                "The preview of a video"
            } else {
                "The previews of 2 videos"
            };
            assert!(window.mutator.restored_draft_notices[identity].starts_with(english_prefix));
            assert!(window.mutator.restored_draft_notices[identity]
                .raw_text()
                .is_none());
            with_preferences(&profile(Language::German, Region::UnitedStates), || {
                window.mutator.locale_changed();
                window.mutator.notice = None;
                window.mutator.show_restored_draft_notice(index);
                let expected = if count == 1 {
                    "Die Vorschau eines Videos"
                } else {
                    "Die Vorschauen von 2 Videos"
                };
                assert!(window
                    .mutator
                    .notice
                    .as_deref()
                    .unwrap()
                    .starts_with(expected));
                assert!(!window.mutator.restored_draft_notices.contains_key(identity));
                window.draw();
                let draft = &window.mutator.chats[index].chat.input;
                assert_eq!(draft.text().as_bytes(), visible.as_bytes());
                assert_eq!(draft.caret(), caret);
                assert_eq!(draft.selection(), selection);
                assert_eq!(std::fs::read(&saved_path).unwrap(), saved_bytes);
                assert_eq!(std::fs::read(&log_path).unwrap(), log_bytes);
                for path in &paths {
                    assert_eq!(
                        std::fs::read(path).unwrap(),
                        b"video bytes {count} Settings"
                    );
                }
            });
        });
    }
}

#[test]
fn unreadable_saved_draft_notice_retains_raw_error_and_saved_file_across_language_change() {
    seeddesk_test_seal::seal_test!();
    with_preferences(&profile(Language::English, Region::Germany), || {
        let mut window = HeadlessMutator::open();
        let frontend = window.mutator.draft_checkpoint.frontend.clone();
        let store = &window.mutator.chat_store;
        let path = crate::frontend_draft_v3_path(store, &frontend).unwrap();
        let bytes = b"invalid saved bytes Settings {count} \xff";
        seeddesk_atomic_file::write(&path, bytes).unwrap();
        let restored = restore_frontend_drafts(store, &frontend, &test_font(), |_| {
            panic!("unreadable drafts cannot request thumbnails");
        })
        .unwrap();
        let notice = restored.problem.unwrap();
        let english = notice.as_str().to_owned();
        let raw_error = english
            .strip_prefix("The saved Mutator drafts are unreadable and have been kept: ")
            .unwrap()
            .to_owned();
        window.mutator.notice = Some(notice);
        with_preferences(&profile(Language::German, Region::Germany), || {
            window.mutator.locale_changed();
            let german = window.mutator.notice.as_deref().unwrap();
            assert_eq!(german.strip_prefix("Die gespeicherten Mutator-Entwürfe sind nicht lesbar und wurden aufbewahrt: ").unwrap().as_bytes(), raw_error.as_bytes());
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
        });
    });
}

#[test]
fn multiple_unreadable_spending_notice_renders_its_count_and_refreshes() {
    seeddesk_test_seal::seal_test!();
    with_preferences(&profile(Language::English, Region::Germany), || {
        let mut window = HeadlessMutator::open();
        for identity in [
            "000000000000000000000000000003de",
            "000000000000000000000000000004de",
        ] {
            let index = window.store_started_chat(identity, "Raw title {count} Settings 日本語");
            window.mutator.chats[index].shared.created_unix_ms = 1_790_812_800_000;
            window.mutator.chats[index].chat.core.spend_availability =
                crate::SpendAvailability::Unreadable {
                    reason: "opaque host reason {count} Settings 日本語".to_owned(),
                };
            window.mutator.chats[index]
                .chat
                .core
                .spend_unreadable_notified = false;
        }
        window.mutator.note_unreadable_spending();
        assert!(window
            .mutator
            .notice
            .as_deref()
            .unwrap()
            .starts_with("2 chats' spending could not be read."));
        assert!(window.mutator.notice.as_ref().unwrap().raw_text().is_none());
        with_preferences(&profile(Language::German, Region::Germany), || {
            window.mutator.locale_changed();
            assert!(window
                .mutator
                .notice
                .as_deref()
                .unwrap()
                .starts_with("Die Ausgaben von 2 Chats"));
            for entry in &window.mutator.chats {
                assert_eq!(
                    entry.chat.core.spend_availability,
                    crate::SpendAvailability::Unreadable {
                        reason: "opaque host reason {count} Settings 日本語".to_owned(),
                    }
                );
            }
        });
    });
}

#[cfg(debug_assertions)]
#[test]
fn owned_notice_factory_reports_missing_plural_argument_without_exposing_detail() {
    with_preferences(&profile(Language::English, Region::Germany), || {
        let detail = "opaque detail never printed {count} Settings 日本語";
        let panic = std::panic::catch_unwind(|| {
            crate::frontend::notice::Notice::navigation_plural(
                "notice.recovered_video_paths",
                2,
                &[],
                Some(detail.to_owned()),
            )
        })
        .expect_err("checked notice construction must reject missing displayed count");
        let text = panic
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| panic.downcast_ref::<&str>().copied())
            .unwrap();
        assert_eq!(
            text,
            "mutator-navigation: notice.recovered_video_paths: Missing message argument"
        );
        assert!(!text.contains(detail));
    });
}

#[test]
fn panel_paste_refusal_refreshes_in_german_and_preserves_query_and_clipboard_bytes() {
    seeddesk_test_seal::seal_test!();
    with_preferences(&profile(Language::English, Region::Germany), || {
        let mut window = HeadlessMutator::open();
        window.mutator.open_chat_search();
        window.focus();
        let query = "Settings {count} /tmp/Ä 日本語";
        window.mutator.chat_search.as_mut().unwrap().query = Editor::with_text(query.to_owned());
        window
            .mutator
            .chat_search
            .as_mut()
            .unwrap()
            .query
            .select_all();
        let selection = window
            .mutator
            .chat_search
            .as_ref()
            .unwrap()
            .query
            .selection();
        let caret = window.mutator.chat_search.as_ref().unwrap().query.caret();
        let bytes = b"opaque copied image bytes Settings {count} \xff".to_vec();
        assert!(window
            .mutator
            .set_clipboard_source(ClipboardSource::Picture {
                kind: &CLIPBOARD_IMAGE_KINDS[0],
                bytes: Arc::new(bytes.clone()),
            }));
        window.ctrl_key(Keysym::v);
        assert_eq!(
            window.mutator.notice.as_deref(),
            Some("This field takes text; the clipboard holds a picture.")
        );
        with_preferences(&profile(Language::German, Region::UnitedStates), || {
            window.mutator.locale_changed();
            assert_eq!(
                window.mutator.notice.as_deref(),
                Some("Dieses Feld nimmt Text an. Die Zwischenablage enthält ein Bild.")
            );
            let panel = window.mutator.chat_search.as_ref().unwrap();
            assert_eq!(panel.query.text().as_bytes(), query.as_bytes());
            assert_eq!(panel.query.selection(), selection);
            assert_eq!(panel.query.caret(), caret);
            assert_eq!(
                window.mutator.copy_source.as_ref().unwrap().1.bytes(),
                bytes
            );
            assert!(window.mutator.pending_pastes.is_empty());
            window.draw();
        });
    });
}

#[test]
fn recovery_ownership_success_clears_its_owned_warning_after_live_german_change() {
    seeddesk_test_seal::seal_test!();
    for key in [
        "notice.draft_recovery_unavailable",
        "notice.could_not_save_the_unsent_drafts_the_window_stay_de6958",
    ] {
        with_preferences(&profile(Language::English, Region::Germany), || {
            let mut window = HeadlessMutator::open();
            window.mutator.set_navigation_notice_with_detail(
                key,
                &[],
                "opaque failure Settings {count} 日本語".to_owned(),
            );
            with_preferences(&profile(Language::German, Region::Germany), || {
                window.mutator.locale_changed();
                assert!(window.mutator.notice.as_ref().unwrap().is_navigation(key));
                let worker = crate::frontend::headless::ManualDraftWorker::install(&mut window);
                assert!(worker
                    .results
                    .send(
                        crate::frontend::state::FrontendDraftOperationResult::RecoveryOwnership {
                            error: None
                        }
                    )
                    .is_ok());
                window.mutator.poll_frontend_drafts();
                assert!(window.mutator.draft_ownership_ready);
                assert!(window.mutator.notice.is_none());
            });
        });
    }
}

#[test]
fn recovery_rows_wrap_live_german_and_keep_geometry_ids_and_saved_bytes() {
    seeddesk_test_seal::seal_test!();
    with_preferences(&profile(Language::English, Region::Germany), || {
        let mut window = HeadlessMutator::open();
        window.focus();
        let store = window.mutator.chat_store.clone();
        let mut saved_files = Vec::new();
        for (frontend, count) in [
            ("550e8400-e29b-41d4-a716-4466554408de", 1),
            ("550e8400-e29b-41d4-a716-4466554409de", 2),
        ] {
            let saved = draft_checkpoint_with(
                frontend,
                None,
                (0..count).map(|index| {
                    (
                        format!("{index:032x}"),
                        durable_test_draft("Settings {count} /tmp/Ä-日本語.txt", 0, 0),
                    )
                }),
            );
            replace_frontend_draft_file(&store, 0, &saved).unwrap();
            let path = frontend_draft_path(&store, frontend).unwrap();
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_times(std::fs::FileTimes::new().set_modified(
                    std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + count as u64),
                ))
                .unwrap();
            saved_files.push((path.clone(), std::fs::read(&path).unwrap()));
        }
        window.settle_filesystem();
        let executor = window.take_disk_queue();
        window.mutator.refresh_recovery_records();
        assert!(window.mutator.settings.recovery.busy);
        let completion = executor
            .execute_next()
            .expect("the actual recovery read is queued");
        assert_eq!(completion.0, "recovery records");
        executor.deliver(completion);
        window.mutator.poll_filesystem();
        assert!(!window.mutator.settings.recovery.busy);
        assert_eq!(window.mutator.settings.recovery.rows.len(), 2);
        let canonical = window
            .mutator
            .settings
            .recovery
            .rows
            .iter()
            .map(|record| (record.identity.clone(), record.description.clone()))
            .collect::<Vec<_>>();
        assert!(window
            .mutator
            .settings
            .recovery
            .rows
            .iter()
            .any(|record| record
                .display_description()
                .contains("One unsent chat draft")));
        let opaque = "external recovery detail Settings {count} Ä-日本語\n".repeat(300);
        window.mutator.settings.recovery.error =
            Some(crate::frontend::notice::Notice::navigation_detail(
                "recovery.error.read",
                opaque.clone(),
            ));
        window.mutator.settings_open = true;
        window.mutator.settings.page = SettingsPage::Backup;
        with_preferences(&profile(Language::German, Region::Germany), || {
            window.mutator.locale_changed();
            assert_eq!(
                window
                    .mutator
                    .settings
                    .recovery
                    .error
                    .as_deref()
                    .unwrap()
                    .strip_prefix("Die gespeicherten Fenster konnten nicht gelesen werden: ")
                    .unwrap()
                    .as_bytes(),
                opaque.as_bytes()
            );
            assert!(window
                .mutator
                .settings
                .recovery
                .rows
                .iter()
                .any(|record| record
                    .display_description()
                    .contains("2 noch nicht gesendete Chat-Entwürfe")));
            let mut line_counts = Vec::new();
            for width in [540, 1500] {
                window.resize(width, 2000);
                window.draw();
                assert!(window.mutator.last_render_error.is_none());
                let sidebar = window.mutator.sidebar_width;
                let page_top =
                    window.mutator.settings_page_top() - window.mutator.settings.recovery.scroll;
                let room = crate::manager_content_column(sidebar, width as i32).1;
                let rows = &window.mutator.settings.recovery.rows;
                let mut total_lines = 0;
                let mut previous_bottom = None;
                for (index, record) in rows.iter().enumerate() {
                    let layout = crate::frontend::recovery::recovery_row_layout(
                        &window.mutator.font,
                        record,
                        room,
                    );
                    assert_eq!(
                        layout
                            .lines
                            .concat()
                            .chars()
                            .filter(|character| !character.is_whitespace())
                            .collect::<String>(),
                        record
                            .display_description()
                            .chars()
                            .filter(|character| !character.is_whitespace())
                            .collect::<String>(),
                        "wrapping keeps every displayed Unicode codepoint"
                    );
                    total_lines += layout.lines.len();
                    for discard in [false, true] {
                        let area = crate::recovery_action_area(
                            &window.mutator.font,
                            sidebar,
                            width as i32,
                            page_top,
                            rows,
                            index,
                            discard,
                        );
                        if let Some(bottom) = previous_bottom {
                            assert!(area.y >= bottom);
                        }
                        let target = crate::settings_panel_target(
                            &window.mutator.font,
                            middle(area),
                            sidebar,
                            width as i32,
                            2000,
                            window.mutator.content_top(),
                            &window.mutator.settings,
                        );
                        assert_eq!(
                            target,
                            Some(if discard {
                                ClickTarget::DiscardRecoveryRecord(index)
                            } else {
                                ClickTarget::OpenRecoveryRecord(index)
                            })
                        );
                    }
                    let action = crate::recovery_action_area(
                        &window.mutator.font,
                        sidebar,
                        width as i32,
                        page_top,
                        rows,
                        index,
                        false,
                    );
                    previous_bottom = Some(action.y + action.height);
                }
                let bottom = crate::recovery_records_bottom(
                    &window.mutator.font,
                    sidebar,
                    width as i32,
                    page_top,
                    rows,
                );
                assert!(bottom >= previous_bottom.unwrap());
                line_counts.push(total_lines);
                window.keep_frame(if width == 540 {
                    "german-recovery-narrow"
                } else {
                    "german-recovery-wide"
                });
            }
            assert!(line_counts[0] > line_counts[1]);
            assert_eq!(
                window
                    .mutator
                    .settings
                    .recovery
                    .rows
                    .iter()
                    .map(|record| (record.identity.clone(), record.description.clone()))
                    .collect::<Vec<_>>(),
                canonical
            );
            for (path, bytes) in &saved_files {
                assert_eq!(std::fs::read(path).unwrap(), *bytes);
            }
        });
    });
}
