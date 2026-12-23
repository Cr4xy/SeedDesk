use super::{
    model::{Controller, Problem},
    service::{self, Application, Mode, Snapshot},
};
use seeddesk_app_services::desktop_service::NoAnswer;
use seeddesk_settings_ui::test_support::{
    form_helpers::{self, press as activate, require_row, FrozenView},
    rect_centre, relay, with_language, AppearanceGuard,
};
use serde_json::json;
use std::collections::VecDeque;

fn snapshot() -> Snapshot {
    Snapshot {
        version: 1,
        rows: ["catalog:first", "desktop:second"]
            .into_iter()
            .map(|source| Application {
                source: source.into(),
                label: "Same display name".into(),
                icon: None,
                thumbnail: None,
                mode: Mode::Alert,
                available: true,
            })
            .collect(),
        offset: 0,
        next: None,
        do_not_disturb: false,
        saving: false,
        unsaved: false,
        error: None,
        unclassified: 0,
    }
}

type Replies = VecDeque<Result<Vec<u8>, NoAnswer>>;

fn fixture(replies: Replies) -> (Controller, relay::Calls) {
    let (relay, calls) = relay::queued(replies);
    (Controller::with_relay(relay), calls)
}

fn answer(snapshot: &Snapshot) -> Result<Vec<u8>, NoAnswer> {
    Ok(serde_json::to_vec(snapshot).unwrap())
}

#[test]
fn choices_use_exact_sources_even_with_identical_names_and_missing_metadata() {
    let mut initial = snapshot();
    initial.rows[1].available = false;
    let mut changed = initial.clone();
    changed.rows[1].mode = Mode::HistoryOnly;
    changed.saving = true;
    changed.unsaved = true;
    let mut dnd = changed.clone();
    dnd.do_not_disturb = true;
    let (mut controller, calls) =
        fixture([answer(&initial), answer(&changed), answer(&dnd)].into());
    controller.refresh();
    controller.set_mode("desktop:second", Mode::HistoryOnly);
    assert_eq!(controller.snapshot().unwrap().rows[0].mode, Mode::Alert);
    assert_eq!(
        controller.snapshot().unwrap().rows[1].mode,
        Mode::HistoryOnly
    );
    assert!(controller.snapshot().unwrap().saving);
    controller.set_do_not_disturb(true);
    assert_eq!(
        calls.lock().unwrap()[1],
        json!({"service":"notification_preferences", "version":1,
        "offset":0,"operation":"set","source":"desktop:second","mode":"history"})
    );
    assert_eq!(calls.lock().unwrap()[2]["enabled"], true);
    assert!(controller.snapshot().unwrap().do_not_disturb);
}

#[test]
fn stale_and_replaced_rows_never_redirect_a_choice_or_send_a_mutation() {
    let mut changed = snapshot();
    changed.rows.remove(0);
    let (mut controller, calls) = fixture(
        [
            answer(&snapshot()),
            Err(NoAnswer::Unreachable("offline".into())),
            answer(&changed),
        ]
        .into(),
    );
    controller.refresh();
    controller.refresh();
    assert!(controller.stale());
    assert_eq!(
        controller.snapshot().unwrap().rows.len(),
        2,
        "failure retains prior evidence"
    );
    controller.set_mode("catalog:first", Mode::Off);
    assert_eq!(controller.problem(), Some(&Problem::InvalidSelection));
    assert_eq!(calls.lock().unwrap().len(), 2);
    controller.refresh();
    controller.set_mode("catalog:first", Mode::Off);
    assert_eq!(
        calls.lock().unwrap().len(),
        3,
        "a vanished source is not its old row number"
    );
}

#[test]
fn an_unanswered_mutation_is_queried_once_and_never_replayed() {
    let mut applied = snapshot();
    applied.rows[0].mode = Mode::Off;
    let (mut controller, calls) = fixture(
        [
            answer(&snapshot()),
            Err(NoAnswer::StillWorking("waiting".into())),
            answer(&applied),
        ]
        .into(),
    );
    controller.refresh();
    controller.set_mode("catalog:first", Mode::Off);
    assert_eq!(controller.snapshot().unwrap().rows[0].mode, Mode::Off);
    assert!(!controller.stale());
    let calls = calls.lock().unwrap();
    assert_eq!(
        calls
            .iter()
            .filter(|call| call["operation"] == "set")
            .count(),
        1
    );
    assert_eq!(calls[2]["operation"], "query");
}

#[test]
fn failed_save_keeps_session_choices_and_retry_waits_for_confirmed_storage() {
    let mut refused = snapshot();
    refused.rows[0].mode = Mode::Off;
    refused.unsaved = true;
    refused.error = Some("Read-only storage".into());
    let mut pending = refused.clone();
    pending.error = None;
    pending.saving = true;
    let mut saved = pending.clone();
    saved.saving = false;
    saved.unsaved = false;
    let (mut controller, calls) =
        fixture([answer(&refused), answer(&pending), answer(&saved)].into());
    controller.refresh();
    assert_eq!(
        controller.problem(),
        Some(&Problem::Refused("Read-only storage".into()))
    );
    assert_eq!(controller.snapshot().unwrap().rows[0].mode, Mode::Off);
    controller.retry();
    assert_eq!(calls.lock().unwrap()[1]["operation"], "retry");
    assert!(controller.snapshot().unwrap().unsaved);
    assert!(controller.snapshot().unwrap().saving);
    controller.refresh();
    assert!(!controller.snapshot().unwrap().unsaved);
    assert_eq!(controller.problem(), None);
}

#[test]
fn unresolved_outcomes_keep_prior_state_and_retry_only_reads_the_desktop() {
    let (mut controller, calls) = fixture(
        [
            answer(&snapshot()),
            Err(NoAnswer::StillWorking("pending".into())),
            Err(NoAnswer::Unreachable("unavailable".into())),
            answer(&snapshot()),
        ]
        .into(),
    );
    controller.refresh();
    controller.set_mode("catalog:first", Mode::Off);
    assert!(controller.stale());
    assert!(matches!(
        controller.problem(),
        Some(Problem::Unconfirmed(_))
    ));
    assert_eq!(controller.snapshot().unwrap().rows[0].mode, Mode::Alert);
    controller.retry();
    assert_eq!(calls.lock().unwrap()[3]["operation"], "query");
    assert!(!controller.stale());
}

#[test]
fn a_bounded_page_refuses_duplicate_or_untrusted_sources_and_malformed_replies() {
    let valid = serde_json::to_value(snapshot()).unwrap();
    for change in [
        json!({"version":2}),
        json!({"next":0}),
        json!({"rows":[{"source":"app_name:first","label":"First","icon":null,"mode":"alert","available":true}]}),
        json!({"rows":[{"source":"catalog:first","label":"First","icon":null,"mode":"unknown","available":true}]}),
        json!({"rows":[valid["rows"][0].clone(),valid["rows"][0].clone()]}),
        json!({"rows":vec![valid["rows"][0].clone();13]}),
    ] {
        let mut bad = valid.clone();
        bad.as_object_mut()
            .unwrap()
            .extend(change.as_object().unwrap().clone());
        assert!(
            service::decode(&serde_json::to_vec(&bad).unwrap()).is_err(),
            "{bad}"
        );
    }
    assert!(service::decode(&vec![b' '; 64 * 1024 + 1]).is_err());
    let (mut controller, _) = fixture([answer(&snapshot()), Ok(b"{}".to_vec())].into());
    controller.refresh();
    controller.refresh();
    assert!(controller.stale());
    assert_eq!(controller.problem(), Some(&Problem::InvalidReply));
    assert_eq!(controller.snapshot().unwrap(), &snapshot());
}

#[test]
fn pagination_uses_the_desktops_offsets_and_cannot_change_an_unlisted_source() {
    let mut first = snapshot();
    first.rows = (0..12)
        .map(|i| Application {
            source: format!("catalog:app{i}"),
            ..first.rows[0].clone()
        })
        .collect();
    first.next = Some(12);
    let mut second = snapshot();
    second.offset = 12;
    let (mut controller, calls) = fixture([answer(&first), answer(&second), answer(&first)].into());
    controller.refresh();
    controller.next_page();
    assert_eq!(calls.lock().unwrap()[1]["offset"], 12);
    controller.set_mode("catalog:app0", Mode::Off);
    assert_eq!(calls.lock().unwrap().len(), 2);
    controller.previous_page();
    assert_eq!(calls.lock().unwrap()[2]["offset"], 0);
}

#[test]
fn catalog_thumbnails_are_bounded_and_decoded_before_the_page_receives_them() {
    let mut page = snapshot();
    page.rows[0].icon = Some(format!("rgba16:{}", "20406080".repeat(256)));
    let decoded = service::decode(&serde_json::to_vec(&page).unwrap()).unwrap();
    let thumbnail = decoded.rows[0].thumbnail.as_ref().unwrap();
    assert_eq!(thumbnail.pixels, vec![[32, 64, 96, 128]; 256]);
    page.rows[0].icon = Some("rgba16:bad".into());
    assert!(service::decode(&serde_json::to_vec(&page).unwrap()).is_err());
    page.rows[0].icon = Some("mail-unread".into());
    assert!(service::decode(&serde_json::to_vec(&page).unwrap())
        .unwrap()
        .rows[0]
        .thumbnail
        .is_none());
}

#[test]
fn previous_uses_actual_cursors_when_encoded_pages_are_shortened() {
    let mut first = snapshot();
    first.next = Some(2);
    let mut second = first.clone();
    second.offset = 2;
    second.next = Some(4);
    let mut third = first.clone();
    third.offset = 4;
    third.next = None;
    let (mut controller, calls) = fixture(
        [
            answer(&first),
            answer(&second),
            answer(&third),
            answer(&second),
            answer(&first),
        ]
        .into(),
    );
    controller.refresh();
    controller.next_page();
    controller.next_page();
    controller.previous_page();
    controller.previous_page();
    assert_eq!(
        calls
            .lock()
            .unwrap()
            .iter()
            .map(|call| call["offset"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        [0, 2, 4, 2, 0]
    );
}

use super::view::{Notifications, Pictures};
use seeddesk_control_ui::{Model, RowKind, View};

fn mode_action(model: &Notifications, mode: &str, index: usize) -> String {
    model
        .view()
        .rows
        .iter()
        .filter_map(|row| row.action_id.as_ref())
        .filter(|id| id.starts_with(&format!("mode:{mode}:")))
        .nth(index)
        .unwrap()
        .clone()
}

#[test]
fn gui_choices_keep_exact_sources_and_never_reuse_removed_row_actions() {
    let mut initial = snapshot();
    initial.rows[0].source = format!("desktop:{}", "x".repeat(248));
    initial.rows[1].available = false;
    let mut changed = initial.clone();
    changed.rows[1].mode = Mode::Off;
    let mut replacement = changed.clone();
    replacement.rows[0].source.pop();
    replacement.rows[0].source.push('y');
    let mut applied = initial.clone();
    applied.rows[0].mode = Mode::HistoryOnly;
    let (controller, calls) = fixture(
        [
            answer(&initial),
            answer(&changed),
            answer(&replacement),
            answer(&initial),
            answer(&applied),
        ]
        .into(),
    );
    let mut model = Notifications::with_controller(controller, Pictures::default());
    model.refresh();
    let old = mode_action(&model, "history", 0);
    let off = mode_action(&model, "off", 1);
    activate(&mut model, &off);
    assert_eq!(calls.lock().unwrap()[1]["source"], "desktop:second");
    activate(&mut model, &off);
    assert_eq!(
        calls.lock().unwrap().len(),
        2,
        "the current choice writes nothing"
    );
    model.refresh();
    assert_ne!(mode_action(&model, "history", 0), old);
    activate(&mut model, &old);
    assert_eq!(
        calls.lock().unwrap().len(),
        3,
        "a delayed press cannot target the replacement"
    );
    assert!(model.view().notice.is_some());
    model.refresh();
    let returned = mode_action(&model, "history", 0);
    assert_ne!(
        returned, old,
        "returning to the list cannot revive an old press"
    );
    activate(&mut model, &returned);
    assert_eq!(calls.lock().unwrap()[4]["source"], initial.rows[0].source);
    assert_eq!(calls.lock().unwrap()[4]["mode"], "history");
}

#[test]
fn gui_live_language_and_retry_preserve_app_identity_and_opaque_failure_detail() {
    use seeddesk_app_services::regional::{self, Language, Preferences};
    regional::with_preferences(&Preferences::default(), || {
        let detail = "  /store/{title} — Grüße 日本語\n";
        let mut failed = snapshot();
        failed.error = Some(detail.into());
        failed.unsaved = true;
        failed.do_not_disturb = true;
        failed.rows[1].available = false;
        failed.unclassified = 2;
        let mut pending = failed.clone();
        pending.saving = true;
        pending.error = None;
        let (controller, calls) = fixture([answer(&failed), answer(&pending)].into());
        let mut model = Notifications::with_controller(controller, Pictures::default());
        model.refresh();
        let english = model.view();
        let identities = |view: &View| {
            view.rows
                .iter()
                .map(|row| (&row.id, &row.action_id))
                .map(|(id, action)| (id.clone(), action.clone()))
                .collect::<Vec<_>>()
        };
        with_language(Language::German, || {
            let german = model.view();
            assert_eq!(identities(&german), identities(&english));
            assert_ne!(german.title, english.title);
            assert!(german.notice.as_deref().unwrap().contains(detail));
            assert!(german.rows.iter().any(|row| row.id.ends_with(":missing")));
            assert!(german
                .rows
                .iter()
                .filter(|row| matches!(row.kind, RowKind::Choice(_)))
                .all(|row| row.enabled));
            assert_eq!(
                require_row(&german, "dnd-switch").action_id.as_deref(),
                Some("dnd-off")
            );
            activate(&mut model, "retry");
            assert_eq!(calls.lock().unwrap()[1]["operation"], "retry");
            assert!(form_helpers::row(&model.view(), "retry").is_none());
            assert_eq!(model.view().notice, None);
            assert!(form_helpers::row(&model.view(), "saving").is_some());
        });
        assert_eq!(
            calls.lock().unwrap().len(),
            2,
            "language changes do not write or read the service"
        );
    });
}

#[test]
fn gui_stale_choices_are_disabled_and_refresh_does_not_replay_them() {
    let (controller, calls) = fixture(
        [
            answer(&snapshot()),
            Err(NoAnswer::Unreachable("offline".into())),
            answer(&snapshot()),
        ]
        .into(),
    );
    let mut model = Notifications::with_controller(controller, Pictures::default());
    model.refresh();
    let off = mode_action(&model, "off", 0);
    model.refresh();
    let stale = model.view();
    assert!(stale
        .rows
        .iter()
        .filter(|row| row.kind.control() && row.id != "refresh")
        .all(|row| !row.enabled));
    assert!(require_row(&stale, "refresh").enabled);
    activate(&mut model, &off);
    assert_eq!(calls.lock().unwrap().len(), 2);
    activate(&mut model, "refresh");
    assert_eq!(mode_action(&model, "off", 0), off);
    assert!(calls
        .lock()
        .unwrap()
        .iter()
        .all(|call| call["operation"] == "query"));
}

#[test]
fn gui_maximum_page_and_utf8_notice_fit_shared_form_limits() {
    let mut full = snapshot();
    full.rows = (0..12)
        .map(|index| Application {
            source: format!("catalog:{index}{}", "x".repeat(240)),
            available: false,
            ..full.rows[0].clone()
        })
        .collect();
    full.offset = 12;
    full.next = Some(24);
    full.unsaved = true;
    full.saving = true;
    full.unclassified = 32;
    full.error = Some("界".repeat(2700));
    let (controller, _) = fixture([answer(&full)].into());
    let mut model = Notifications::with_controller(controller, Pictures::default());
    model.refresh();
    let view = model.view();
    assert!(view.rows.len() < 128);
    assert_eq!(
        view.rows
            .iter()
            .filter(|row| matches!(row.kind, RowKind::Choice(_)))
            .count(),
        36
    );
    assert!(view
        .rows
        .iter()
        .all(|row| row.id.len() <= 128 && row.action_id.as_ref().is_none_or(|id| id.len() <= 256)));
    let notice = view.notice.unwrap();
    assert!(notice.len() <= 4096);
    assert!(notice.ends_with('…'));
}

#[test]
fn gui_english_and_german_frames_share_visible_hit_targets_and_catalog_pictures() {
    use seeddesk_app_drawing::{geom::Rect, text::Text};
    use seeddesk_app_services::regional::Language;
    use seeddesk_control_ui::form::App;
    use seeddesk_ui::appearance::{self, TextSize};
    let _guard = AppearanceGuard::capture();
    let before = appearance::current();
    for (language, width, height, percent) in [
        (Language::English, 780, 1200, 100),
        (Language::German, 780, 1200, 100),
        (Language::German, 420, 700, 160),
    ] {
        let mut appearance = before.clone();
        appearance.preferences.text_size = TextSize::from_percent(percent);
        appearance::adopt(appearance);
        with_language(language, || {
            let mut current = snapshot();
            current.rows[0].icon = Some(format!("rgba16:{}", "20406080".repeat(256)));
            current.rows[1].available = false;
            current.rows[1].label = "Unavailable app {title} — Grüße 日本語".into();
            let (controller, calls) = fixture([answer(&current)].into());
            let pictures = Pictures::default();
            let mut model = Notifications::with_controller(controller, pictures.clone());
            model.refresh();
            let view = model.view();
            let heading = view
                .rows
                .iter()
                .find(|row| row.id.starts_with("app:"))
                .unwrap();
            let icon = pictures
                .of(heading.id.strip_prefix("app:").unwrap())
                .unwrap();
            assert_eq!(
                icon.pixels()[0],
                0x804080bf,
                "premultiplied service pixels become straight canvas pixels"
            );
            let mut app = App::new(
                Text::new().unwrap(),
                &view.title,
                Box::new(FrozenView(view.clone())),
                Box::new(|| {}),
                crate::form::STYLE,
            );
            app.resized(width, height);
            assert_eq!(app.view, view);
            let mut seen = std::collections::BTreeSet::new();
            let furthest = app.extent().furthest();
            for offset in (0..=furthest).step_by(8).chain([furthest]) {
                let extent = app.extent();
                app.scroll.set(offset, extent);
                for (index, rect) in app.layout() {
                    let row = &app.view.rows[index];
                    if !row.kind.control() {
                        continue;
                    }
                    let shown = app.visible_rect(rect);
                    assert_eq!(shown.intersect(Rect::new(0, 0, width, height)), shown);
                    let (x, y) = rect_centre(shown);
                    assert_eq!(app.hit(x, y), Some(index));
                    if shown == rect {
                        seen.insert(row.id.clone());
                    }
                }
                // Keep representative beginning/end frames, through the common
                // opt-in PNG recorder, rather than every scroll position.
                if offset == 0 || offset == furthest {
                    let frame = crate::test_support::keep_rendered(width, height, 1, |canvas| {
                        seeddesk_control_ui::paint::frame(canvas, &app);
                        super::page::hang(canvas, &app, &pictures);
                    });
                    assert!(frame.bytes.iter().any(|byte| *byte != 0));
                }
            }
            assert!(
                app.view
                    .rows
                    .iter()
                    .filter(|row| row.kind.control())
                    .all(|row| seen.contains(&row.id)),
                "all controls can be reached by scrolling"
            );
            assert_eq!(
                calls.lock().unwrap().len(),
                1,
                "painting and layout never call the desktop"
            );
        });
    }
}

#[test]
fn a_refused_choice_is_explained_until_the_person_acts_again() {
    let mut refused = snapshot();
    refused.error = Some("Unlock the screen first.".into());
    let (controller, _) = fixture(
        [
            answer(&snapshot()),
            answer(&refused),
            answer(&snapshot()),
            answer(&snapshot()),
            Err(NoAnswer::Unreachable("offline".into())),
            answer(&snapshot()),
            answer(&snapshot()),
        ]
        .into(),
    );
    let mut model = Notifications::with_controller(controller, Pictures::default());
    model.refresh();
    let off = mode_action(&model, "off", 0);
    activate(&mut model, &off);
    let said = |model: &Notifications, words: &str| {
        model
            .view()
            .notice
            .is_some_and(|notice| notice.matches(words).count() == 1)
    };
    assert!(said(&model, "Unlock the screen first."));
    // The desktop says it only in its answer to the change.
    model.refresh();
    assert!(said(&model, "Unlock the screen first."));
    activate(&mut model, "refresh");
    assert_eq!(model.view().notice, None);

    activate(&mut model, &off);
    assert!(said(&model, "offline"));
    model.refresh();
    assert!(said(&model, "offline"));
    assert!(
        require_row(&model.view(), "dnd-switch").enabled,
        "the desktop answers again, so the choices work again"
    );
    activate(&mut model, "refresh");
    assert_eq!(model.view().notice, None);
}

#[test]
fn choices_not_on_disk_are_unsaved_and_a_save_under_way_is_looked_at_soon() {
    let mut saving = snapshot();
    saving.saving = true;
    let mut failed = snapshot();
    failed.unsaved = true;
    let (controller, calls) = fixture(
        [
            answer(&snapshot()),
            answer(&saving),
            answer(&failed),
            answer(&snapshot()),
        ]
        .into(),
    );
    let mut model = Notifications::with_controller(controller, Pictures::default());
    model.refresh();
    assert!(model.unsaved().is_none());
    let usual = model.refresh_within().unwrap();
    let off = mode_action(&model, "off", 0);
    activate(&mut model, &off);
    assert!(model.unsaved().is_some());
    assert!(model.refresh_within().unwrap() < usual);
    model.refresh();
    assert_eq!(model.refresh_within(), Some(usual));
    let save = model.unsaved().expect("the save failed").save;
    activate(&mut model, &save);
    assert_eq!(calls.lock().unwrap()[3]["operation"], "retry");
    assert!(model.unsaved().is_none());
}

#[test]
fn each_apps_choices_are_one_radio_group() {
    let (controller, _) = fixture([answer(&snapshot())].into());
    let mut model = Notifications::with_controller(controller, Pictures::default());
    model.refresh();
    let groups: Vec<_> = model
        .view()
        .rows
        .into_iter()
        .filter(|row| matches!(row.kind, RowKind::Choice(_)))
        .map(|row| row.group.expect("a choice belongs to its app"))
        .collect();
    assert_eq!(groups.len(), 6);
    assert!(groups[..3].iter().all(|group| *group == groups[0]));
    assert!(groups[3..].iter().all(|group| *group == groups[3]));
    assert_ne!(groups[0], groups[3]);
}
