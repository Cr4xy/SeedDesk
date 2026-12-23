//! The real Startup page over a deterministic Background transport double.
use super::*;
use crate::pages::startup::{
    app::Target,
    background::{self, Action, ActionState},
    inspect, paint,
};
use seeddesk_app_services::background_portal::{
    BackgroundPermission, BackgroundReply, BackgroundSnapshot,
};
use seeddesk_locale::Language;
use seeddesk_settings_ui::test_support::{command_by_name, Frame};

fn data(revision: u64) -> BackgroundSnapshot {
    serde_json::from_value(serde_json::json!({
        "revision": revision,
        "preferences": [{"principal": "fixture.app", "permission": "allow", "startup": null}],
        "owners": [{
            "owner": {"principal": "fixture.app", "application_instance": {"identity": "launch", "serial": 1},
                "scope": {"relay": {"pid": 12, "start_ticks": 24}, "caller": {"pid": 18, "start_ticks": 36}, "sender": ":1.8"}},
            "background": true, "status": {"message": "Refresh {value} 日本語", "reported_at_millis": 20}
        }]
    })).unwrap()
}
fn app() -> App {
    let mut app = App::fixture();
    app.background = background::Background::fixture(data(1));
    app
}
fn select_permission(app: &mut App) {
    let area = layout::controls(app)
        .into_iter()
        .find(|c| c.target == Target::PermissionRow(0))
        .unwrap()
        .visible;
    let (x, y) = area.middle();
    app.press(x, y);
    app.release(x, y);
}
#[track_caller]
fn action(app: &mut App, action: Action) {
    let label = app.background_control(action).unwrap().label.to_string();
    let table = app.command_table();
    let command = command_by_name(&table, &label);
    assert!(command.enabled);
    assert!(app.run_table_command(command.action));
}

#[track_caller]
fn complete_read(app: &mut App, snapshot: BackgroundSnapshot) {
    let mut calls = app.background.take_test_calls();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].target().is_none());
    calls
        .pop()
        .unwrap()
        .complete(BackgroundReply::Settings { snapshot });
    app.poll();
}

#[track_caller]
fn complete_only(app: &mut App, reply: BackgroundReply) {
    let mut calls = app.background.take_test_calls();
    assert_eq!(calls.len(), 1);
    calls.pop().unwrap().complete(reply);
    app.poll();
}
fn show_button(app: &mut App, action: Action) -> (f64, f64) {
    let extent = layout::extent(app, crate::pages::startup::app::ScrollPane::Detail);
    app.detail_scroll.page_by(100, 0, extent);
    let control = layout::controls(app)
        .into_iter()
        .find(|c| c.target == Target::Background(action))
        .unwrap();
    assert_eq!(control.area, control.visible);
    control.visible.middle()
}
#[test]
fn background_rows_require_a_trusted_association_and_keep_ordinary_controls() {
    let mut app = app();
    app.view.rows[0].id = "fixture.app.desktop".into();
    app.view.rows[0].name = "fixture.app".into();
    assert_eq!(app.permission_principals().len(), 1);
    assert!(app.background_panel().is_none());
    assert!(app.enabled(Target::Once));
    assert!(app.enabled(Target::Start));
    select_permission(&mut app);
    assert_eq!(app.selected_list_index(), 1);
    assert_eq!(app.view.rows[0].id, "fixture.app.desktop");
    assert!(!app.enabled(Target::Once));
    assert!(!app.enabled(Target::Start));
    assert!(!layout::controls(&app).iter().any(|c| c.target.is_mode()));
    assert!(app.background_panel().is_some());
    app.selected_background = None;
    app.view.rows[0].managed_principal = Some(data(1).preferences[0].principal.clone());
    assert!(app.permission_principals().is_empty());
    assert!(app.background_panel().is_some());
    assert!(app.enabled(Target::Once));
}
#[test]
fn background_reads_follow_activation_explicit_refresh_and_mutation_completion_only() {
    let mut app = app();
    app.shown(true);
    app.shown(true);
    complete_read(&mut app, data(1));
    app.poll();
    assert!(app.background.take_test_calls().is_empty());
    select_permission(&mut app);
    action(&mut app, Action::Revoke);
    let mut calls = app.background.take_test_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].target().unwrap().expected_revision, 1);
    let mut revoked = data(2);
    revoked.preferences[0].permission = BackgroundPermission::Block;
    revoked.owners[0].background = false;
    calls.pop().unwrap().complete(BackgroundReply::Settings {
        snapshot: revoked.clone(),
    });
    app.poll();
    complete_read(&mut app, revoked);
    app.poll();
    assert!(app.background.take_test_calls().is_empty());
    app.shown(false);
    app.shown(true);
    assert_eq!(app.background.take_test_calls().len(), 1);
}
#[test]
fn background_press_cannot_retarget_after_snapshot_or_selection_changes() {
    let mut app = app();
    select_permission(&mut app);
    let (x, y) = show_button(&mut app, Action::EnableSeparateStartup);
    app.press(x, y);
    app.background.refresh();
    complete_read(&mut app, data(2));
    app.release(x, y);
    assert!(app.background.take_test_calls().is_empty());
    let (x, y) = show_button(&mut app, Action::EnableSeparateStartup);
    app.press(x, y);
    app.shown(false);
    app.release(x, y);
    assert!(app.background.take_test_calls().is_empty());
}
#[test]
fn background_buttons_keep_the_exact_owner_and_revision_until_completion() {
    let mut app = app();
    select_permission(&mut app);
    let expected = app
        .background_control(Action::EnableSeparateStartup)
        .unwrap()
        .target;
    let (x, y) = show_button(&mut app, Action::EnableSeparateStartup);
    app.press(x, y);
    app.release(x, y);
    let mut calls = app.background.take_test_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].target(), Some(&expected));
    assert_eq!(
        app.background.model.action.as_ref().unwrap().state,
        ActionState::Pending
    );
    assert!(!app.enabled(Target::Background(Action::EnableSeparateStartup)));
    calls.pop().unwrap().complete(BackgroundReply::NotAllowed);
    app.poll();
    assert_eq!(
        app.background.model.action.as_ref().unwrap().state,
        ActionState::Refused
    );
    assert!(app.background.message.is_trouble());
    assert!(!app.enabled(Target::Background(Action::EnableSeparateStartup)));
}
#[test]
fn background_detail_wraps_and_scrolls_all_four_controls_in_both_languages() {
    crate::service_locale::CATALOG.validate().unwrap();
    for language in [Language::English, Language::German] {
        crate::service_locale::in_language(language, || {
            let mut app = app();
            select_permission(&mut app);
            app.resized(650, 380);
            let detail = layout::background_detail(&app);
            assert!(detail.height > layout::detail_viewport(&app).height);
            assert!(detail
                .words
                .iter()
                .any(|word| word.text.contains("Refresh {value}")));
            let mut seen = Vec::new();
            for _ in 0..30 {
                let viewport = layout::detail_viewport(&app);
                for control in layout::controls(&app) {
                    if let Target::Background(action) = control.target {
                        assert!(control.area.width <= viewport.width);
                        if control.area == control.visible && !seen.contains(&action) {
                            seen.push(action);
                        }
                    }
                }
                let extent = layout::extent(&app, crate::pages::startup::app::ScrollPane::Detail);
                app.detail_scroll.page_by(1, metric_for_overlap(), extent);
                Frame::render(app.width, app.height, 1, |canvas| {
                    paint::frame(canvas, &app)
                });
                let inventory = inspect::inventory(&app, 128);
                assert!(inventory.nodes_complete);
            }
            assert_eq!(seen.len(), 4);
        });
    }
}
fn metric_for_overlap() -> usize {
    seeddesk_ui::appearance::metric(80) as usize
}

#[test]
fn background_test_window_locale_flip_renders_without_reissuing_pending_action() {
    let mut app = app();
    select_permission(&mut app);
    action(&mut app, Action::EnableSeparateStartup);
    let calls = app.background.take_test_calls();
    let expected = calls[0].target().cloned();
    let mut window = crate::test_support::open_page_window(
        1280,
        1000,
        crate::page::PageId::Startup,
        Box::new(StartupPage { app }),
        true,
    );
    let before = window.frame().pixels;
    crate::service_locale::in_language(Language::German, || {
        window.regional_changed(true);
        let after = window.frame().pixels;
        assert_ne!(before, after);
        let page =
            crate::test_support::page_mut::<StartupPage>(&mut window, crate::page::PageId::Startup);
        assert!(page.app.background.take_test_calls().is_empty());
        assert_eq!(
            page.app
                .background
                .model
                .action
                .as_ref()
                .map(|action| &action.target),
            expected.as_ref()
        );
        assert_eq!(page.app.background.model.snapshot().unwrap(), &data(1));
        assert!(layout::background_detail(&page.app)
            .words
            .iter()
            .any(|word| word.text.contains("Hintergrundberechtigungen")));
    });
}

#[test]
fn background_explicit_refresh_reads_once_and_keeps_native_startup_controls() {
    let mut app = app();
    let label = crate::service_locale::text("Refresh startup applications");
    let table = app.command_table();
    let command = command_by_name(&table, label).action;
    app.run_table_command(command);
    complete_read(&mut app, data(2));
    app.poll();
    assert!(app.background.take_test_calls().is_empty());
    assert_eq!(app.view.rows[0].mode, "once");
}

#[test]
fn background_refusal_stays_visible_through_completion_refresh_and_locale_change() {
    let mut app = app();
    app.shown(true);
    complete_read(&mut app, data(1));
    select_permission(&mut app);
    action(&mut app, Action::EnableSeparateStartup);
    complete_only(&mut app, BackgroundReply::NotAllowed);
    assert!(app.background_status().is_trouble());
    complete_read(&mut app, data(1));
    assert!(app.background_status().is_trouble());
    crate::service_locale::in_language(Language::German, || {
        app.appearance_changed();
        assert_eq!(
            app.background_status().text(),
            "Der Desktop hat diese Hintergrundänderung abgelehnt."
        );
    });
}

#[test]
fn an_entrys_background_permissions_start_below_everything_said_about_the_entry() {
    let mut app = app();
    app.view.rows[0].managed_principal = Some(data(1).preferences[0].principal.clone());
    app.selected_background = None;
    let press = |app: &mut App, target: Target| {
        let (x, y) = layout::controls(app)
            .into_iter()
            .find(|control| control.target == target)
            .unwrap()
            .visible
            .middle();
        app.press(x, y);
        app.release(x, y);
    };
    press(&mut app, Target::Start);
    let asked = app.confirm.clone();
    assert!(asked.is_some());
    let mut tops = Vec::new();
    for noted in [false, true] {
        if noted {
            press(&mut app, Target::Disabled);
            assert!(app.choice_note().is_some());
        }
        for confirming in [false, true] {
            app.confirm = asked.clone().filter(|_| confirming);
            let detail = layout::background_detail(&app);
            let top = detail
                .words
                .first()
                .expect("the permissions are shown")
                .area
                .y;
            let start = layout::detail_area(&app, 320 + 4 * 42, 34);
            assert!(start.y + seeddesk_app_widgets::theme::button_height() <= top);
            if let Some(note) = layout::choice_note_area(&app) {
                assert!(note.bottom() <= top, "{confirming} {noted}");
            }
            assert!(!confirming || layout::detail_area(&app, 536, 96).bottom() <= top);
            tops.push(top);
        }
    }
    assert_eq!(tops[..2], tops[2..], "an answered save moves no button");
    Frame::render(app.width, app.height, 1, |canvas| {
        paint::frame(canvas, &app)
    })
    .keep(seeddesk_app_media::frame_png::keep);
}
