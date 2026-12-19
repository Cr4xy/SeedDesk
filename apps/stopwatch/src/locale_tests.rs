use crate::fixture::german;
use seeddesk_app_services::regional::{self, Preferences};
#[test]
fn catalog_is_complete() {
    crate::locale::CATALOG.validate().unwrap();
}

#[test]
fn german_commands_duration_and_long_setter_preserve_saved_name_and_drafts() {
    let mut session = crate::model::Session::default();
    session.countdowns[0].name = "Save Memory 東京 /tmp/timer".into();
    let app = crate::fixture::with("german-locale", session);
    let mut window = crate::fixture::window(app);
    window.with(|clock, _| {
        clock.app.tab = crate::app::Tab::Countdown;
        clock.app.field.set("1:23");
        clock.app.name_field.set("Memory draft 東京");
    });
    regional::with_preferences(&german(), || {
        window.regional_changed(true);
        let app = &window.app().app;
        assert_eq!(app.field.text(), "1:23");
        assert_eq!(app.name_field.text(), "Memory draft 東京");
        assert_eq!(
            app.session.countdowns[0].name,
            "Save Memory 東京 /tmp/timer"
        );
        assert_eq!(crate::format::phrase(61_000), "1 Minute und 1 Sekunde");
        assert_eq!(crate::format::phrase(120_000), "2 Minuten");
        assert_eq!(window.title(), "Stoppuhr");
        assert!(app
            .command_table()
            .commands
            .iter()
            .any(|command| command.name.contains("Countdown")));
        let layout = crate::layout::compute(app);
        let setter = layout.setter().unwrap();
        assert!(
            setter.name_label().width
                >= app.text.measure(
                    crate::locale::text(crate::app::NAME_LABEL),
                    crate::theme::text_size()
                )
        );
        assert!(setter.field().width > 0);
        assert_eq!(crate::format::clock(83_000), "01:23");
    });
    regional::with_preferences(&Preferences::default(), || {
        window.regional_changed(true);
        assert_eq!(window.title(), "Stopwatch");
        assert_eq!(window.app().app.field.text(), "1:23");
    });
}

#[test]
fn clock_refusal_sidecar_preserves_legacy_wire_bytes_and_renders_live() {
    use crate::clock::{Clock, Operation, Receipt, RefusalReason, Request};
    let bytes = r#"{"identity":7,"revision":3,"added":null,"refusal":"Memory Save 東京"}"#;
    let legacy: Receipt = serde_json::from_str(bytes).unwrap();
    assert_eq!(legacy.refusal_reason, None);
    assert_eq!(serde_json::to_string(&legacy).unwrap(), bytes);
    let mut clock = Clock::new(crate::model::Session::default(), 1);
    let request = crate::fixture::request(
        1,
        8,
        0,
        Operation::Rename {
            timer: 0,
            name: "Memory Save 東京".into(),
        },
    );
    let before = serde_json::to_vec(&request).unwrap();
    assert_eq!(before, r#"{"protocol":1,"epoch":1,"identity":8,"moment":0,"operation":{"Rename":{"timer":0,"name":"Memory Save 東京"}}}"#.as_bytes());
    let accepted = clock.apply(0, request.clone());
    assert_eq!(accepted.refusal_reason, None);
    assert_eq!(serde_json::to_vec(&request).unwrap(), before);
    assert_eq!(clock.session.countdowns[0].name, "Memory Save 東京");
    let rejected = clock.apply(
        0,
        Request {
            operation: Operation::Hold(999),
            ..request
        },
    );
    assert_eq!(rejected.refusal_reason, Some(RefusalReason::TimerRemoved));
    assert_eq!(
        rejected.refusal.as_deref(),
        Some(RefusalReason::TimerRemoved.key())
    );
    let owned = crate::locale::owned(rejected.refusal_reason.unwrap().key(), &[], None);
    let mut notice: seeddesk_app_widgets::status_line::Status = Default::default();
    notice
        .say_owned(owned, seeddesk_app_widgets::status_line::Tone::Trouble)
        .unwrap();
    regional::with_preferences(&german(), || {
        notice.refresh_language().unwrap();
        assert!(notice.text().contains("entfernt"));
        assert_eq!(clock.session.countdowns[0].name, "Memory Save 東京");
    });
    regional::with_preferences(&Preferences::default(), || {
        notice.refresh_language().unwrap();
        assert_eq!(notice.text(), RefusalReason::TimerRemoved.key());
    });
}

#[test]
fn real_window_rewords_retained_clock_refusal_and_preserves_draft() {
    let mut clock = crate::clock::Clock::new(crate::model::Session::default(), 1);
    let (mut app, requests) = crate::fixture::connected("german-refusal-window", &clock);
    assert!(app.act(crate::app::Action::StartStop));
    requests.borrow_mut()[0].epoch = 9;
    crate::fixture::deliver(&mut clock, 0, &mut app, &requests);
    app.field.set("1:23 Memory");
    let mut window = crate::fixture::window(app);
    regional::with_preferences(&german(), || {
        window.regional_changed(true);
        assert!(window.app().app.status().text.contains("Zeitdienst"));
        assert_eq!(window.app().app.field.text(), "1:23 Memory");
    });
    regional::with_preferences(&Preferences::default(), || {
        window.regional_changed(true);
        assert!(window
            .app()
            .app
            .status()
            .text
            .contains("clock owner changed"));
        assert_eq!(window.app().app.field.text(), "1:23 Memory");
    });
}
#[test]
fn a_long_timer_name_stays_whole_and_its_notification_and_commands_show_its_start() {
    let mut session = crate::model::Session::default();
    let name = "Memory Save 東京 ".repeat(600);
    session.countdowns[0].name = name.clone();
    session.countdowns[0].countdown = crate::model::Countdown::started(1000, 0);
    session.settle(1000);
    let mut app = crate::fixture::with("german-long-name", session);
    regional::with_preferences(&german(), || {
        let (slot, note) = crate::desktop::finished(
            &app.session.countdowns[0],
            &seeddesk_app_services::localtime::TimeZone::utc(),
        );
        assert!(slot.starts_with(name.trim()));
        assert_eq!(app.session.countdowns[0].name, name.trim());
        // The desktop refuses a summary longer than it shows.
        assert!(note.summary.chars().count() <= 256);
        assert!(note.summary.len() <= 4 * 256);
        assert!(note.summary.starts_with("Memory Save 東京"));
        assert!(note.summary.ends_with("… beendet"));
        // Every command naming the countdown is built, which a name longer
        // than a message argument once made impossible.
        app.show(crate::app::Tab::Countdown);
        let table = app.command_table();
        let select = table.get(1000).expect("the countdown's command");
        assert!(select.name.starts_with("Countdown auswählen: Memory Save"));
        assert!(select.name.chars().count() < 80);
    });
}

#[test]
fn long_saved_name_retains_complete_countdown_action_across_languages() {
    let mut session = crate::model::Session::default();
    let name = "Opaque Memory 東京".repeat(400);
    session.countdowns[0].name = name.clone();
    let mut app = crate::fixture::with("german-long-action", session);
    assert!(app.run_countdown(120_000));
    regional::with_preferences(&german(), || {
        app.language_changed();
        assert!(app.status().text.contains("Countdown läuft"));
        assert!(app.status().text.ends_with(&name));
        assert_eq!(app.session.countdowns[0].name.as_bytes(), name.as_bytes());
    });
    regional::with_preferences(&Preferences::default(), || {
        app.language_changed();
        assert!(app.status().text.contains("Counting down 2 minutes."));
        assert!(app.status().text.ends_with(&name));
    });
}

#[test]
fn an_invalid_duration_notice_refreshes_without_changing_the_draft() {
    let mut app = crate::fixture::app("german-duration-refusal");
    app.show(crate::app::Tab::Countdown);
    app.field.set("not a duration Memory");
    app.act(crate::app::Action::Countdown);
    regional::with_preferences(&german(), || {
        app.language_changed();
        assert_eq!(
            app.status().text,
            crate::locale::text(crate::format::DURATION_REFUSED)
        );
        assert_eq!(app.field.text(), "not a duration Memory");
    });
    regional::with_preferences(&Preferences::default(), || {
        app.language_changed();
        assert_eq!(app.status().text, crate::format::DURATION_REFUSED);
        assert_eq!(app.field.text(), "not a duration Memory");
    });
}
