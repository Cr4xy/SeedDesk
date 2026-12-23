use super::*;
use crate::test_support::{keep_rendered, open_page_window, page_mut};
use seeddesk_app_services::camera_portal::{
    CameraCallerIdentity, CameraGrantView, CameraPermissionEntry, CameraSettingsCommand,
};
use seeddesk_settings_ui::test_support::{
    german_us as german, left_press, left_release, pointer_motion, rect_centre as centre,
    with_language, AppearanceGuard,
};
use std::sync::mpsc;

fn snapshot() -> CameraSnapshot {
    CameraSnapshot {
        revision: 3,
        backend: CameraBackendStatus::Ready,
        present: true,
        persistence: CameraPersistenceStatus::Saved,
        entries: vec![CameraPermissionEntry {
            principal: "registered:reader".into(),
            label: "Reader".into(),
            permission: CameraPermission::Allow,
        }],
        grants: vec![CameraGrantView {
            caller: Some(CameraCallerIdentity {
                pid: 123,
                start_ticks: 456,
            }),
            id: 7,
            principal: Some("registered:reader".into()),
            label: "Reader".into(),
            remote_count: 1,
        }],
    }
}

#[track_caller]
fn deliver_snapshot(page: &mut CameraPage, at: Instant, result: Result<CameraSnapshot, Failure>) {
    let (send, receive) = mpsc::channel();
    assert!(page
        .model
        .start_using(CameraSettingsCommand::Snapshot, true, at, || receive));
    send.send(result).unwrap();
    assert!(page.poll(None, at));
}

#[track_caller]
fn page(snapshot: CameraSnapshot) -> CameraPage {
    let mut page = CameraPage::new(Text::new().expect("the compiled-in font"));
    deliver_snapshot(&mut page, Instant::now(), Ok(snapshot));
    page.resized(850, 622);
    page
}

#[test]
fn camera_page_reenables_controls_after_a_retained_terminal_receipt() {
    let mut page = page(snapshot());
    let now = Instant::now();
    let (send, receive) = mpsc::channel();
    assert!(page
        .model
        .start_using(CameraSettingsCommand::Stop { grant: 7 }, false, now, || {
            receive
        }));
    page.pending = Some(Action::Stop { grant: 7 });
    assert!(!page.enabled());
    let mut stopped = snapshot();
    stopped.revision += 1;
    stopped.grants.clear();
    send.send(Ok(stopped)).unwrap();
    assert!(page.poll(None, now));
    assert_eq!(
        page.model.foreground_work().unwrap().state,
        WorkState::Succeeded
    );
    assert!(page.enabled());
    assert!(page.pending.is_none());
    assert_eq!(page.status_words().text, text("saved"));
}

#[test]
fn camera_page_publishes_exact_caller_and_stop_from_one_complete_inventory() {
    let mut page = page(snapshot());
    let inventory = page.inventory_payload(128);
    assert!(inventory.nodes_complete);
    let row = inventory
        .nodes
        .iter()
        .position(|n| n.control_id.as_deref() == Some("camera.grant.7"))
        .unwrap();
    let value = serde_json::to_value(&inventory.nodes[row].value).unwrap();
    assert_eq!(value["namespace"], "camera.grant");
    assert_eq!(value["identity"], "7");
    assert_eq!(value["incarnation"], "123:456");
    assert_eq!(value["complete"], true);
    let stop = inventory
        .nodes
        .iter()
        .find(|n| n.control_id.as_deref() == Some("camera.stop.7"))
        .unwrap();
    assert_eq!(stop.parent, Some(row));
    assert!(stop.interaction.supports_press);
    page.model.shown.as_mut().unwrap().grants[0].caller = None;
    let inventory = page.inventory_payload(128);
    let row = inventory
        .nodes
        .iter()
        .find(|n| n.control_id.as_deref() == Some("camera.grant.7"))
        .unwrap();
    let value = serde_json::to_value(&row.value).unwrap();
    assert_eq!(value["complete"], false);
    assert_eq!(value["incarnation"], "");
}

#[test]
fn camera_inventory_bounds_help_rows_and_multiline_status_without_changing_display_text() {
    use seeddesk_app_drawing::widget::MAX_LABEL_CHARS;

    for language in [regional::Language::English, regional::Language::German] {
        with_language(language, || {
            for unsaved in [false, true] {
                let mut data = snapshot();
                let name = "Reader application ".repeat(12);
                data.entries[0].label = name.clone();
                data.grants[0].label = name.clone();
                if unsaved {
                    data.persistence = CameraPersistenceStatus::Failed {
                        principal: data.entries[0].principal.clone(),
                        previous: CameraPermission::Ask,
                    };
                }
                assert!(data.validate());
                let mut page = page(data);
                page.resized(850, 2400);
                let layout = page.layout();
                let help = layout
                    .words
                    .iter()
                    .find(|word| word.text == text("entries-help"))
                    .unwrap();
                assert!(help.text.chars().count() > MAX_LABEL_CHARS);
                assert!(layout.rows.iter().all(|row| row.label == name));
                if unsaved {
                    assert!(page.status_words().text.contains('\n'));
                }

                let inventory = page.inventory_payload(128);
                assert!(inventory.nodes_complete);
                assert_eq!(inventory.nodes_total, Some(inventory.nodes.len()));
                for node in &inventory.nodes {
                    assert!(!node.label.is_empty());
                    assert!(node.label.chars().count() <= MAX_LABEL_CHARS);
                    assert!(!node.label.chars().any(char::is_control));
                }
                let row = inventory
                    .nodes
                    .iter()
                    .position(|node| node.control_id.as_deref() == Some("camera.grant.7"))
                    .unwrap();
                let value = serde_json::to_value(&inventory.nodes[row].value).unwrap();
                assert_eq!(value["incarnation"], "123:456");
                let stop = inventory
                    .nodes
                    .iter()
                    .find(|node| node.control_id.as_deref() == Some("camera.stop.7"))
                    .unwrap();
                assert_eq!(stop.parent, Some(row));
                assert!(stop.interaction.supports_press);
                assert!(inventory
                    .nodes
                    .iter()
                    .any(|node| { node.control_id.as_deref() == Some("camera-status") }));
            }
        });
    }
}

#[test]
fn camera_page_hiding_cancels_confirmation_without_reporting_success() {
    let mut page = page(snapshot());
    page.shown(true);
    let now = Instant::now();
    let (cancel, token) = seeddesk_app_services::desktop_service::subscription_pair();
    let (_send, receive) = mpsc::channel();
    let (pending_send, pending_receive) = mpsc::channel();
    assert!(page.model.start_confirmation_using(
        CameraSettingsCommand::SetPermission {
            principal: "registered:reader".into(),
            permission: CameraPermission::Block
        },
        now,
        receive,
        pending_receive,
        cancel
    ));
    pending_send.send(snapshot()).unwrap();
    assert!(page.poll(None, now));
    assert!(page.model.awaiting_confirmation());
    page.shown(false);
    assert!(!page.model.awaiting_confirmation());
    assert!(matches!(
        token.subscribe(b"never-sent"),
        Err(seeddesk_app_services::desktop_service::SubscriptionError::Cancelled)
    ));
    assert_eq!(
        page.model.foreground_work().unwrap().state,
        WorkState::Pending
    );
}

#[test]
fn camera_page_reports_the_effective_unsaved_permission_and_keeps_row_text_clear() {
    let mut failed = snapshot();
    failed.entries[0].permission = CameraPermission::Block;
    failed.persistence = CameraPersistenceStatus::Failed {
        principal: "registered:reader".into(),
        previous: CameraPermission::Allow,
    };
    let page = page(failed);
    let words = page.status_words().text;
    assert!(words.contains("This session uses: Always block"));
    assert!(words.contains("saved choice applies: Always allow"));
    let layout = page.layout();
    let row = layout
        .rows
        .iter()
        .find(|r| matches!(r.selection, Selection::Permission(_)))
        .unwrap();
    let text_bottom = row.area.y + metric(6) + 2 * page.line();
    assert!(layout
        .controls
        .iter()
        .filter(|c| c.row.as_ref() == Some(&row.selection))
        .all(|c| c.area.y >= text_bottom && c.area.bottom() <= row.area.bottom()));
}

fn painted(page: &mut CameraPage) -> Vec<u8> {
    keep_rendered(page.width, page.height, 1, |canvas| page.paint(canvas)).bytes
}

#[track_caller]
fn open_window(page: CameraPage) -> seeddesk_app_window::shell::test::TestWindow<crate::Settings> {
    open_page_window(
        1280,
        1000,
        crate::page::PageId::Camera,
        Box::new(page),
        true,
    )
}

#[track_caller]
fn camera(
    window: &mut seeddesk_app_window::shell::test::TestWindow<crate::Settings>,
) -> &mut CameraPage {
    page_mut::<CameraPage>(window, crate::page::PageId::Camera)
}

#[test]
fn camera_catalog_and_navigation_cover_both_languages_with_complete_templates() {
    WORDS.validate().unwrap();
    crate::localization::CATALOG.validate().unwrap();
    let entry = crate::page::entry(crate::page::PageId::Camera);
    for language in [regional::Language::English, regional::Language::German] {
        for key in std::iter::once(entry.title)
            .chain(std::iter::once(entry.summary))
            .chain(entry.every_setting())
        {
            crate::localization::CATALOG.text(language, key).unwrap();
        }
        with_language(language, || {
            for backend in [
                CameraBackendStatus::Ready,
                CameraBackendStatus::NoCamera,
                CameraBackendStatus::Unavailable,
                CameraBackendStatus::NewLoginNeeded,
            ] {
                assert!(!backend_words(backend).is_empty());
            }
            assert_ne!(
                backend_words(CameraBackendStatus::NewLoginNeeded),
                backend_words(CameraBackendStatus::Unavailable)
            );
            assert_ne!(
                failure_words(&Failure::Refused(CameraError::NewLoginNeeded)),
                failure_words(&Failure::Refused(CameraError::BackendUnavailable))
            );
            for failure in [
                Failure::Unreachable,
                Failure::Unconfirmed,
                Failure::InvalidReply,
                Failure::Refused(CameraError::Stale),
                Failure::Refused(CameraError::Cancelled),
                Failure::Refused(CameraError::Denied),
                Failure::Refused(CameraError::NotAllowed),
                Failure::Refused(CameraError::PersistenceFailed),
                Failure::Refused(CameraError::BackendUnavailable),
                Failure::Refused(CameraError::NoCamera),
                Failure::Refused(CameraError::NewLoginNeeded),
                Failure::Refused(CameraError::LimitReached),
                Failure::Refused(CameraError::InvalidArgument),
            ] {
                assert!(!failure_words(&failure).is_empty());
            }
            for current in PERMISSIONS {
                for saved in PERMISSIONS {
                    for key in ["entry-unsaved", "unsaved"] {
                        let shown = decisions(key, current, saved);
                        assert!(shown.contains(permission_label(current)));
                        assert!(shown.contains(permission_label(saved)));
                        assert!(!shown.contains('{'));
                    }
                }
            }
            let mut snapshot = snapshot();
            snapshot.grants[0].remote_count = 2;
            let page = page(snapshot);
            assert!(page.layout().rows[0].detail.contains(&regional::integer(2)));
        });
    }
    regional::with_preferences(&german(), || {
        assert_eq!(entry.display_title(), "Kamera");
        assert!(crate::shell::search::hits("Kameradatenschutz").contains(
            &crate::shell::search::Hit::Setting(crate::page::PageId::Camera, "Camera privacy")
        ));
    });
}

#[test]
fn camera_window_language_flip_keeps_opaque_labels_ids_selection_and_search_draft() {
    regional::with_preferences(&regional::Preferences::default(), || {
        let mut snapshot = snapshot();
        snapshot.entries[0].label = "Always allow {saved} — 日本語".into();
        snapshot.grants[0].label = "Stop".into();
        let mut page = page(snapshot.clone());
        assert!(page
            .model
            .select(Selection::Permission(snapshot.entries[0].principal.clone())));
        page.keyboard = true;
        page.focus = Some("camera.set.block.registered:reader".into());
        let mut window = open_window(page);
        window.app_mut().shell.search.set("Camera {opaque} 日本語");
        let before = camera(&mut window).inventory_payload(128);
        let frame = window.frame().pixels;
        regional::with_preferences(&german(), || {
            window.regional_changed(true);
            let after = camera(&mut window).inventory_payload(128);
            let identities = |inventory: &WidgetInventoryPayload| {
                inventory
                    .nodes
                    .iter()
                    .filter(|node| node.control_id.is_some())
                    .map(|node| {
                        (
                            node.control_id.clone(),
                            node.value.clone(),
                            node.interaction,
                        )
                    })
                    .collect::<Vec<_>>()
            };
            assert_eq!(identities(&after), identities(&before));
            assert!(after.nodes.iter().any(|node| node.label == "Beenden"));
            assert!(after
                .nodes
                .iter()
                .any(|node| node.label == "Immer erlauben"));
            assert!(after
                .nodes
                .iter()
                .any(|node| node.label.starts_with("Stop Hat die Kamera")));
            assert!(after
                .nodes
                .iter()
                .any(|node| node.label.starts_with(&snapshot.entries[0].label)));
            assert_eq!(camera(&mut window).model.shown, Some(snapshot.clone()));
            assert_eq!(
                camera(&mut window).focus.as_deref(),
                Some("camera.set.block.registered:reader")
            );
            assert_eq!(window.app().shell.search.text(), "Camera {opaque} 日本語");
            assert_ne!(window.frame().pixels, frame);
            let inventory =
                crate::shell::inspect::inventory(&mut window.app_mut().shell, 2048).unwrap();
            assert!(inventory["nodes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|node| node["control_id"] == "camera-page" && node["label"] == "Kamera"));
        });
        window.regional_changed(true);
        assert_eq!(camera(&mut window).model.shown, Some(snapshot));
        assert!(camera(&mut window)
            .inventory_payload(128)
            .nodes
            .iter()
            .any(
                |node| node.label == "Stop" && node.control_id.as_deref() == Some("camera.stop.7")
            ));
    });
}

#[test]
fn camera_language_refresh_preserves_pending_confirmation_and_its_terminal_receiver() {
    regional::with_preferences(&regional::Preferences::default(), || {
        let mut page = page(snapshot());
        page.shown(true);
        let now = Instant::now();
        let (cancel, token) = seeddesk_app_services::desktop_service::subscription_pair();
        let (send, receive) = mpsc::channel();
        let (pending_send, pending_receive) = mpsc::channel();
        let action = Action::SetPermission {
            principal: "registered:reader".into(),
            permission: CameraPermission::Block,
        };
        assert!(page.model.start_confirmation_using(
            action.command(),
            now,
            receive,
            pending_receive,
            cancel
        ));
        page.pending = Some(action.clone());
        let work = page.model.foreground_work().cloned();
        regional::with_preferences(&german(), || {
            page.appearance_changed();
            assert_eq!(page.status_words().text, text("changing"));
            assert_eq!(page.model.foreground_work().cloned(), work);
        });
        pending_send.send(snapshot()).unwrap();
        assert!(page.poll(None, now));
        let mut window = open_window(page);
        regional::with_preferences(&german(), || {
            window.regional_changed(true);
            let page = camera(&mut window);
            assert!(page.model.awaiting_confirmation());
            assert_eq!(page.pending, Some(action));
            assert_eq!(page.model.foreground_work().cloned(), work);
            assert_eq!(page.status_words().text, text("confirm"));
            assert!(page
                .inventory_payload(128)
                .nodes
                .iter()
                .filter(|node| node.interaction.interactive)
                .all(|node| !node.interaction.supports_press));
            assert!(page.model.busy());
            assert_eq!(page.model.shown, Some(snapshot()));
            // Language refresh did not replace the original worker. Its exact
            // injected terminal still ends it, with the uncertainty retained.
            send.send(Err(Failure::Unconfirmed)).unwrap();
            assert!(page.poll(None, now));
            assert_eq!(
                page.model.foreground_work().unwrap().state,
                WorkState::Failed
            );
            assert_eq!(page.model.failure, Some(Failure::Unconfirmed));
            assert_eq!(page.status_words().text, text("failure-unconfirmed"));
        });
        window.regional_changed(true);
        assert_eq!(
            camera(&mut window).status_words().text,
            text("failure-unconfirmed")
        );
        assert!(matches!(
            token.subscribe(b"never-sent"),
            Err(seeddesk_app_services::desktop_service::SubscriptionError::Cancelled)
        ));
    });
}

#[test]
fn camera_language_refresh_keeps_scroll_failure_and_unbounded_opaque_detail() {
    regional::with_preferences(&regional::Preferences::default(), || {
        let mut data = snapshot();
        data.entries[0].permission = CameraPermission::Block;
        data.persistence = CameraPersistenceStatus::Failed {
            principal: "registered:reader".into(),
            previous: CameraPermission::Allow,
        };
        let mut page = page(data);
        let opaque = "Always allow {session} — 日本語 ".repeat(200);
        page.model.shown.as_mut().unwrap().entries[0].label = opaque.clone();
        page.resized(480, 360);
        page.scroll.set(10, page.extent());
        assert_eq!(page.scroll.pixels(), 10);
        let failure = page.model.failure.clone();
        regional::with_preferences(&german(), || {
            page.appearance_changed();
            assert_eq!(page.scroll.pixels(), 10);
            assert_eq!(page.model.failure, failure);
            assert_eq!(page.model.shown.as_ref().unwrap().entries[0].label, opaque);
            let words = page.status_words().text;
            assert!(words.starts_with("Die Kameraentscheidung konnte nicht gespeichert werden."));
            assert!(words.contains("In dieser Sitzung gilt: Immer blockieren"));
            assert!(words.contains("gespeicherte Entscheidung: Immer erlauben"));
            assert!(words.ends_with(&opaque));
        });
        assert!(page.status_words().text.ends_with(&opaque));
    });
}

#[test]
fn german_camera_layout_measures_controls_wraps_details_and_shares_paint_inspection_input() {
    use seeddesk_ui::appearance::{Snapshot, TextSize};
    let mut appearance = Snapshot::default();
    appearance.preferences.text_size = TextSize::from_percent(160);
    let _guard = AppearanceGuard::adopt(appearance);
    regional::with_preferences(&german(), || {
        let mut data = snapshot();
        data.persistence = CameraPersistenceStatus::Failed {
            principal: "registered:reader".into(),
            previous: CameraPermission::Ask,
        };
        let mut page = page(data);
        for width in [480, 850] {
            page.resized(width, 1600);
            let layout = page.layout();
            assert!(layout
                .words
                .iter()
                .any(|word| word.text == text("entries-help") && word.area.height > page.line()));
            let inventory = page.inventory_payload(128);
            assert!(inventory.nodes_complete);
            for row in &layout.rows {
                assert_eq!(row.label_area.intersect(row.area), row.label_area);
                assert_eq!(row.detail_area.intersect(row.area), row.detail_area);
                let needed = wrap(
                    &page.text,
                    &row.detail,
                    row.detail_area.width,
                    text_pixels(11.5),
                )
                .len();
                assert_eq!(
                    row.detail_area.height,
                    i32::try_from(needed).unwrap() * page.line()
                );
            }
            for (index, control) in layout.controls.iter().enumerate() {
                assert_eq!(
                    control.area.intersect(layout.viewport),
                    control.area,
                    "{}",
                    control.label
                );
                let required = match control.kind {
                    Kind::Choice { .. } => {
                        choice::radio_width(&page.text, &control.label, &RadioStyle::standard())
                    }
                    _ => page.button_width(&control.label),
                };
                assert!(control.area.width >= required, "{}", control.label);
                let (x, y) = centre(control.area);
                assert_eq!(page.control_at(&layout, x, y), Some(index));
                let node = inventory
                    .nodes
                    .iter()
                    .find(|node| node.control_id.as_deref() == Some(control.control_id.as_str()))
                    .unwrap();
                assert_eq!(node.label, control.label);
                assert_eq!(
                    serde_json::to_value(&node.region).unwrap(),
                    serde_json::to_value(WidgetRegion::logical(control.area)).unwrap()
                );
                let inspection = serde_json::to_value(page.payload(x, y).unwrap()).unwrap();
                assert!(inspection.to_string().contains(&control.label));
                if let Some(selection) = &control.row {
                    let row = layout
                        .rows
                        .iter()
                        .find(|row| &row.selection == selection)
                        .unwrap();
                    assert_eq!(control.area.intersect(row.area), control.area);
                    if matches!(selection, Selection::Permission(_)) {
                        assert!(control.area.y >= row.detail_area.bottom());
                    }
                }
                assert!(layout.controls[index + 1..]
                    .iter()
                    .all(|other| control.area.intersect(other.area).is_empty()));
            }
            assert!(painted(&mut page).iter().any(|pixel| *pixel != 0));
        }
    });
}

#[test]
fn camera_loading_empty_failure_and_persistence_views_follow_language_without_work() {
    let mut unread = CameraPage::new(Text::new().unwrap());
    unread.resized(850, 622);
    assert!(unread.model.foreground_work().is_none());
    regional::with_preferences(&german(), || {
        unread.appearance_changed();
        assert_eq!(unread.layout().words[0].text, text("reading"));
        unread.model.failure = Some(Failure::Unreachable);
        unread.appearance_changed();
        let inventory = unread.inventory_payload(128);
        assert!(inventory.nodes.iter().any(|node| node.control_id.as_deref()
            == Some("camera.read_again")
            && node.label == "Erneut lesen"
            && node.interaction.supports_press));
        assert!(unread.model.foreground_work().is_none());
        for backend in [
            CameraBackendStatus::Ready,
            CameraBackendStatus::NoCamera,
            CameraBackendStatus::Unavailable,
            CameraBackendStatus::NewLoginNeeded,
        ] {
            let mut empty = snapshot();
            empty.backend = backend;
            empty.present = backend == CameraBackendStatus::Ready;
            empty.entries.clear();
            empty.grants.clear();
            let mut page = page(empty);
            for persistence in [
                CameraPersistenceStatus::Saving,
                CameraPersistenceStatus::Saved,
            ] {
                page.model.shown.as_mut().unwrap().persistence = persistence.clone();
                page.appearance_changed();
                let inventory = page.inventory_payload(128);
                for label in [
                    backend_words(backend),
                    text("grants-heading"),
                    text("grants-unsandboxed"),
                    text("grants-empty"),
                    text("entries-empty"),
                    text(if persistence == CameraPersistenceStatus::Saving {
                        "saving"
                    } else {
                        "saved"
                    }),
                ] {
                    assert!(
                        inventory
                            .nodes
                            .iter()
                            .any(|node| node.label == label_of(label)),
                        "{label}"
                    );
                }
                assert!(page.model.foreground_work().is_none());
            }
        }
    });
}

#[test]
fn camera_held_control_uses_action_identity_across_translated_geometry() {
    regional::with_preferences(&regional::Preferences::default(), || {
        let mut page = page(snapshot());
        let now = Instant::now();
        let control = page
            .layout()
            .controls
            .into_iter()
            .find(|control| control.control_id == "camera.set.block.registered:reader")
            .unwrap();
        page.pressed = Some(control.clone());
        page.focus = Some(control.control_id.clone());
        page.model.press(control.action.clone().unwrap());
        regional::with_preferences(&german(), || {
            page.appearance_changed();
            let layout = page.layout();
            let (index, translated) = layout
                .controls
                .iter()
                .enumerate()
                .find(|(_, known)| known.control_id == control.control_id)
                .unwrap();
            assert_ne!(translated.label, control.label);
            assert_eq!(translated.action, control.action);
            assert_eq!(
                page.button_state(index, translated, now),
                ButtonState::Pressed
            );
            assert_eq!(page.focus.as_deref(), Some(control.control_id.as_str()));
            assert!(page.model.foreground_work().is_none());
        });
        assert!(!page.model.release(false, now));
        assert!(page.model.foreground_work().is_none());
    });
}

fn control<'a>(layout: &'a Layout, id: &str) -> (usize, &'a Control) {
    layout
        .controls
        .iter()
        .enumerate()
        .find(|(_, control)| control.control_id == id)
        .unwrap()
}

fn sent(page: &CameraPage) -> Vec<CameraSettingsCommand> {
    page.model
        .sent
        .iter()
        .flatten()
        .map(|sent| sent.command.clone())
        .collect()
}

fn two_grants() -> CameraSnapshot {
    let mut data = snapshot();
    let mut other = data.grants[0].clone();
    other.id = 8;
    other.label = "Recorder".into();
    other.principal = None;
    data.grants.push(other);
    data
}

#[test]
fn camera_read_failure_that_moves_stop_buttons_holds_pointer_presses_for_the_settling_interval() {
    regional::with_preferences(&regional::Preferences::default(), || {
        let mut page = page(two_grants());
        page.model.sent = Some(Vec::new());
        // Narrow enough that the failure sentence wraps and is laid out in
        // full above the grants, pushing both Stop buttons down.
        page.resized(320, 900);
        let start = Instant::now();
        assert!(!page.poll(None, start));
        let before = page.guarded_layout(start);

        let at = start + Duration::from_secs(2);
        deliver_snapshot(&mut page, at, Err(Failure::Unreachable));
        assert_eq!(page.model.failure, Some(Failure::Unreachable));
        let after = page.guarded_layout(at);
        assert!(after
            .words
            .iter()
            .any(|w| w.text == text("failure-unreachable")));
        let (old, _) = control(&before, "camera.stop.8");
        let (index, moved) = control(&after, "camera.stop.8");
        assert!(moved.area.y > before.controls[old].area.y);
        let aim = centre(moved.area);
        assert_ne!(page.control_at(&before, aim.0, aim.1), Some(old));
        assert_eq!(page.button_state(index, moved, at), ButtonState::Disabled);
        assert_eq!(
            page.moved.wait(at),
            Some(seeddesk_ui::appearance::TARGET_SETTLE)
        );

        let selected = page.model.selected.clone();
        for late in [Duration::ZERO, Duration::from_millis(499)] {
            page.pointer_at(&pointer_motion(0), aim, at + late);
            assert!(page.hover.is_none());
            assert!(!page.pointer_at(&left_press(0), aim, at + late));
            assert!(page.pressed.is_none());
            assert!(!page.pointer_at(&left_release(0), aim, at + late));
            assert_eq!(page.model.selected, selected);
            assert!(sent(&page).is_empty());
        }
        let stop = Action::Stop { grant: 8 };
        assert_eq!(moved.action, Some(stop.clone()));

        let settled = at + seeddesk_ui::appearance::TARGET_SETTLE;
        assert!(page.poll(None, settled));
        assert_eq!(page.moved.wait(settled), None);
        let layout = page.guarded_layout(settled);
        let (index, moved) = control(&layout, "camera.stop.8");
        assert_ne!(
            page.button_state(index, moved, settled),
            ButtonState::Disabled
        );
        assert!(page.pointer_at(&left_press(0), aim, settled));
        assert!(page.pointer_at(&left_release(0), aim, settled));
        assert_eq!(sent(&page), vec![stop.command()]);
    });
}

#[test]
fn camera_press_before_a_notice_moves_its_stop_never_activates_it_afterwards() {
    regional::with_preferences(&regional::Preferences::default(), || {
        let mut page = page(two_grants());
        page.model.sent = Some(Vec::new());
        page.resized(320, 900);
        let start = Instant::now();
        let before = page.guarded_layout(start);
        let (_, stop) = control(&before, "camera.stop.8");
        assert!(page.pointer_at(&left_press(0), centre(stop.area), start));
        assert!(page.pressed.is_some());
        deliver_snapshot(&mut page, start, Err(Failure::Unreachable));
        let settled = start + seeddesk_ui::appearance::TARGET_SETTLE;
        assert!(page.poll(None, settled));
        let layout = page.guarded_layout(settled);
        let (_, moved) = control(&layout, "camera.stop.8");
        // Released on the same Stop after it settled: the press began before
        // it moved, so it asks for nothing.
        assert!(page.pointer_at(&left_release(0), centre(moved.area), settled));
        assert!(sent(&page).is_empty());
    });
}

#[test]
fn camera_scroll_resize_and_language_never_hold_controls() {
    regional::with_preferences(&regional::Preferences::default(), || {
        let mut data = two_grants();
        data.persistence = CameraPersistenceStatus::Failed {
            principal: "registered:reader".into(),
            previous: CameraPermission::Ask,
        };
        let mut page = page(data);
        let now = Instant::now();
        page.guarded_layout(now);
        page.resized(320, 300);
        let extent = page.extent();
        page.scroll.reveal(400, 10, extent);
        assert!(page.scroll.pixels() > 0);
        regional::with_preferences(&german(), || page.appearance_changed());
        let layout = page.guarded_layout(now);
        assert!(layout
            .controls
            .iter()
            .all(|control| page.moved.enabled(&control.control_id, now)));
        assert_eq!(page.moved.wait(now), None);
    });
}

/// Previously, the page drew a scrollbar the wheel moved, but a press on it
/// only looked for a control or a row there and found none.
#[test]
fn camera_scrollbar_takes_a_press_and_carries_its_thumb() {
    regional::with_preferences(&regional::Preferences::default(), || {
        let mut page = page(two_grants());
        let now = Instant::now();
        page.resized(320, 300);
        let layout = page.guarded_layout(now);
        let (bar, extent) = page.scrollbar(&layout).expect("a short page overflows");
        assert!(bar.is_shown());
        let range = usize::try_from(bar.range()).unwrap();
        assert!(range > 0);
        let column = f64::from(bar.track.x + bar.track.width / 2);
        let foot = f64::from(bar.track.y + bar.track.height - 1);
        assert!(page.pointer_at(&left_press(0), (column, foot), now));
        assert_eq!(
            page.scroll.within(extent),
            range,
            "a press at the track's foot carries the page to its end"
        );
        assert!(page.pointer_at(&pointer_motion(0), (column - 40.0, -400.0), now));
        assert_eq!(
            page.scroll.within(extent),
            0,
            "the held thumb follows the pointer back to the top however far it drifts"
        );
        assert!(page.pointer_at(&left_release(0), (column - 40.0, -400.0), now));
        assert!(!page.scroll.held(), "the button up lets the thumb go");
        assert!(page.pressed.is_none(), "and the bar pressed no control");
        page.pointer_at(&pointer_motion(0), (column, foot), now);
        assert_eq!(
            page.scroll.within(extent),
            0,
            "a pointer moving on carries nothing"
        );
    });
}

fn failed_block(previous: CameraPermission) -> CameraSnapshot {
    let mut data = snapshot();
    data.entries[0].permission = CameraPermission::Block;
    data.persistence = CameraPersistenceStatus::Failed {
        principal: "registered:reader".into(),
        previous,
    };
    data
}

#[test]
fn camera_failed_block_is_retried_by_choosing_always_block_again() {
    let block = Action::SetPermission {
        principal: "registered:reader".into(),
        permission: CameraPermission::Block,
    };
    for keyboard in [false, true] {
        regional::with_preferences(&regional::Preferences::default(), || {
            let mut page = page(failed_block(CameraPermission::Allow));
            page.model.sent = Some(Vec::new());
            let now = Instant::now();
            let words = page.status_words().text;
            assert!(words.contains("Choose “Always block” again to try saving it."));
            let layout = page.guarded_layout(now);
            let (index, chosen) = control(&layout, "camera.set.block.registered:reader");
            assert_eq!(chosen.kind, Kind::Choice { chosen: true });
            assert_eq!(chosen.action, Some(block.clone()));
            assert_ne!(page.button_state(index, chosen, now), ButtonState::Disabled);
            let chosen = chosen.clone();
            if keyboard {
                page.focus = Some(chosen.control_id.clone());
                assert!(page.activate(&chosen, now));
            } else {
                assert!(page.pointer_at(&left_press(0), centre(chosen.area), now));
                assert!(page.pointer_at(&left_release(0), centre(chosen.area), now));
            }
            assert_eq!(sent(&page), vec![block.command()]);
            assert_eq!(page.pending, Some(block.clone()));
            assert!(!page.enabled());
        });
    }
}

#[test]
fn camera_block_retry_cancel_refail_and_success_keep_session_block_until_saved() {
    regional::with_preferences(&regional::Preferences::default(), || {
        let block = Action::SetPermission {
            principal: "registered:reader".into(),
            permission: CameraPermission::Block,
        };
        let mut page = page(failed_block(CameraPermission::Allow));
        page.shown(true);
        page.model.sent = Some(Vec::new());
        let now = Instant::now();
        let mut revision = 3;
        let retry = |page: &mut CameraPage, answer: Result<CameraSnapshot, Failure>| {
            let layout = page.guarded_layout(now);
            let (_, chosen) = control(&layout, "camera.set.block.registered:reader");
            assert_eq!(chosen.action, Some(block.clone()));
            let chosen = chosen.clone();
            assert!(page.activate(&chosen, now));
            let sent = page.model.sent.as_mut().unwrap().pop().unwrap();
            assert_eq!(sent.command, block.command());
            sent.pending
                .send(page.model.shown.clone().unwrap())
                .unwrap();
            assert!(page.poll(None, now));
            assert!(page.model.awaiting_confirmation());
            sent.answer.send(answer).unwrap();
            assert!(page.poll(None, now));
            assert!(!page.model.busy());
        };
        // Keeping the change on the desktop's question writes nothing: the
        // failure and its retry stay.
        retry(&mut page, Err(Failure::Refused(CameraError::Cancelled)));
        assert_eq!(
            page.model.shown.as_ref().unwrap().persistence,
            failed_block(CameraPermission::Allow).persistence
        );
        revision += 1;
        let mut refailed = failed_block(CameraPermission::Allow);
        refailed.revision = revision;
        retry(&mut page, Ok(refailed));
        assert_eq!(
            page.model.failure,
            Some(Failure::Refused(CameraError::PersistenceFailed))
        );
        let layout = page.guarded_layout(now);
        let (_, chosen) = control(&layout, "camera.set.block.registered:reader");
        assert_eq!(chosen.kind, Kind::Choice { chosen: true });
        assert_eq!(chosen.action, Some(block.clone()));
        revision += 1;
        let mut saved = failed_block(CameraPermission::Allow);
        saved.revision = revision;
        saved.persistence = CameraPersistenceStatus::Saved;
        retry(&mut page, Ok(saved));
        assert!(page.model.failure.is_none());
        assert_eq!(page.status_words().text, text("saved"));
        let layout = page.guarded_layout(now);
        let (_, chosen) = control(&layout, "camera.set.block.registered:reader");
        assert_eq!(chosen.action, None);
        assert!(page.model.sent.as_ref().unwrap().is_empty());
    });
}

#[test]
fn camera_only_the_failed_block_of_its_own_app_becomes_a_retry() {
    regional::with_preferences(&regional::Preferences::default(), || {
        let chosen = |data: CameraSnapshot, id: &str| {
            let page = page(data);
            let layout = page.layout();
            let (_, control) = control(&layout, id);
            (control.action.clone(), page.status_words().text)
        };
        let retry = "again to try saving it";
        let mut saved = failed_block(CameraPermission::Allow);
        saved.persistence = CameraPersistenceStatus::Saved;
        let (action, words) = chosen(saved, "camera.set.block.registered:reader");
        assert_eq!(action, None);
        assert!(!words.contains(retry));
        // A failed Allow or Forget leaves Ask in force, which is no remembered
        // entry at all: nothing offers to save Ask, and no retry is promised.
        let mut ask = failed_block(CameraPermission::Block);
        ask.entries.clear();
        assert!(ask.validate());
        let page = page(ask);
        assert!(page
            .layout()
            .controls
            .iter()
            .all(|control| !control.control_id.starts_with("camera.set.")));
        assert!(!page.status_words().text.contains(retry));
        // Another app's failure does not make this app's Block a retry.
        let mut other = failed_block(CameraPermission::Allow);
        other.entries.push(CameraPermissionEntry {
            principal: "registered:writer".into(),
            label: "Writer".into(),
            permission: CameraPermission::Block,
        });
        other.persistence = CameraPersistenceStatus::Failed {
            principal: "registered:reader".into(),
            previous: CameraPermission::Allow,
        };
        assert!(other.validate());
        let (action, _) = chosen(other, "camera.set.block.registered:writer");
        assert_eq!(action, None);
    });
}

#[test]
fn camera_block_retry_wording_is_complete_in_german() {
    regional::with_preferences(&german(), || {
        let page = page(failed_block(CameraPermission::Allow));
        let words = page.status_words().text;
        assert!(words.contains("Wählen Sie erneut „Immer blockieren“"));
        assert!(!words.contains('{'));
    });
}

#[test]
fn camera_keyboard_reaches_a_moved_stop_while_the_pointer_is_held_off() {
    regional::with_preferences(&regional::Preferences::default(), || {
        let mut page = page(two_grants());
        page.model.sent = Some(Vec::new());
        page.resized(320, 900);
        let start = Instant::now();
        page.guarded_layout(start);
        deliver_snapshot(&mut page, start, Err(Failure::Unreachable));
        let layout = page.guarded_layout(start);
        let (_, moved) = control(&layout, "camera.stop.8");
        assert!(!page.moved.enabled(&moved.control_id, start));
        // Enter on the focused control activates it; the guard holds off only
        // the pointer.
        let moved = moved.clone();
        page.focus = Some(moved.control_id.clone());
        assert!(page.activate(&moved, start));
        assert_eq!(sent(&page), vec![Action::Stop { grant: 8 }.command()]);
    });
}

/// A name too long for its row is shortened by the drawing alone, so a copy
/// takes all of it.
#[test]
fn camera_long_app_names_are_shown_shortened_and_copied_whole() {
    let long = "Reader of every document in the house ".repeat(6);
    let long = long.trim_end();
    let mut data = snapshot();
    data.entries[0].label = long.to_owned();
    assert!(data.validate());
    let mut page = page(data);
    let size = (850, 1200);
    page.resized(size.0, size.1);
    let ((), shown) = seeddesk_app_drawing::shown_text::recording(Vec::new(), (1, size), || {
        painted(&mut page);
    });
    let name = shown
        .lines()
        .iter()
        .find(|line| line.whole.as_deref() == Some(long))
        .expect("the row keeps the whole name");
    assert_ne!(&*name.text, long, "shortened to fit its row");
}
