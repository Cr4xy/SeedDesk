use super::{fixture, inspect, layout, paint, shutdown_shortcut::Choice};
use seeddesk_locale::Language;
use seeddesk_settings_ui::test_support::{rect_centre, with_language, Frame};

fn command_actions(app: &super::app::App) -> Vec<u32> {
    app.command_table()
        .commands
        .into_iter()
        .map(|command| command.action)
        .collect()
}

fn render_kept(app: &super::app::App) -> Frame {
    Frame::render(app.width, app.height, 1, |canvas| paint::frame(canvas, app))
        .with_keep(seeddesk_app_media::frame_png::keep)
}

#[test]
fn german_keyboard_controls_preserve_layout_names_codes_and_command_actions() {
    let mut app = fixture::app();
    let canonical = app.in_use.clone();
    let english = app.command_table();
    let english_actions: Vec<_> = english.commands.iter().map(|c| c.action).collect();
    assert!(english
        .commands
        .iter()
        .any(|command| command.name == "Use the same layout in all windows" && command.checked));
    assert!(english.commands.iter().any(|command| command.name
        == "Remember a layout for each open window"
        && !command.checked));
    assert!(english
        .commands
        .iter()
        .any(|command| command.name == "Retry layout preference" && !command.enabled));
    with_language(Language::German, || {
        app.resized(1000, 800);
        let german = app.command_table();
        assert_eq!(
            german.commands.iter().map(|c| c.action).collect::<Vec<_>>(),
            english_actions
        );
        assert!(german
            .commands
            .iter()
            .any(|c| c.name == "Tastaturbelegungen zurücksetzen"));
        assert_eq!(Choice::Ask.label(), "Nachfragen");
        assert!(german.commands.iter().any(|command| command.name
            == "In allen Fenstern dieselbe Tastaturbelegung verwenden"
            && command.checked));
        assert!(german.commands.iter().any(|command| command.name
            == "Tastaturbelegung für jedes offene Fenster merken"
            && !command.checked));
        assert_eq!(
            crate::localization::text("Updating layout preference…"),
            "Einstellung für Tastaturbelegungen wird geändert…"
        );
        assert!(german.commands.iter().any(|command| command.name
            == "Einstellung für Tastaturbelegungen erneut abfragen"
            && !command.enabled));
        assert_eq!(Choice::Ask.key(), "ask");
        assert_eq!(app.in_use, canonical);
        let placed = layout::compute(&app);
        let frame = render_kept(&app);
        assert!(frame.bytes.iter().any(|byte| *byte != 0));
        let nodes = inspect::inventory(&app, 2048);
        assert!(nodes
            .nodes
            .iter()
            .any(|node| node.label == "Tastaturbelegung des Desktops verwenden"));
        assert!(!placed.window.is_empty());
    });
}

#[test]
fn long_external_layout_names_keep_canonical_commands_without_formatter_panics() {
    let mut app = fixture::app();
    let opaque = "Keyboard {layout} Grüße 日本語 ".repeat(250);
    let before = command_actions(&app);
    app.in_use[0].name = opaque.clone();
    with_language(Language::German, || {
        app.appearance_changed();
        let table = app.command_table();
        assert_eq!(
            table
                .commands
                .iter()
                .map(|command| command.action)
                .collect::<Vec<_>>(),
            before
        );
        assert!(table.commands.iter().any(|command| command
            .name
            .starts_with("Verwenden Sie diese Tastaturbelegung:")
            && command.name.ends_with(&opaque)));
        assert_eq!(app.in_use[0].name, opaque);
        let frame = Frame::render(app.width, app.height, 1, |canvas| {
            paint::frame(canvas, &app);
        });
        assert!(frame.bytes.iter().any(|pixel| *pixel != 0));
    });
}

#[test]
fn desktop_shortcuts_refresh_words_without_changing_bindings_or_save_state() {
    use super::{app::Target, desktop_shortcuts, shortcuts};
    use std::{cell::Cell, rc::Rc};

    let mut app = fixture::app();
    app.shortcuts.open = true;
    app.shortcuts.desktop = true;
    app.shortcuts.rows = vec![
        shortcuts::Row {
            application: desktop_shortcuts::CATEGORY.into(),
            id: "close".into(),
            description: "Close window".into(),
            kind: "desktop".into(),
            trigger: Some("<Super>z".into()),
            enabled: true,
            live: true,
            save_status: Some("saving".into()),
            ..shortcuts::Row::default()
        },
        shortcuts::Row {
            application: desktop_shortcuts::CATEGORY.into(),
            id: "entry/example.desktop".into(),
            application_label: "Available {app} 日本語".into(),
            description: "Application {action} Grüße 日本語 ".repeat(180),
            kind: "launch".into(),
            trigger: Some("<Ctrl><Alt>F9".into()),
            enabled: false,
            live: false,
            save_error: Some("Saved {provider}: Gerät nicht verfügbar".into()),
            ..shortcuts::Row::default()
        },
    ];
    app.resized(1000, 1000);
    let rows = app.shortcuts.rows.clone();
    let requests = Rc::new(Cell::new(0));
    let observed = requests.clone();
    super::service::stand_a_desktop_up(move |_| {
        observed.set(observed.get() + 1);
        panic!("a language refresh must not request a binding change or launch")
    });
    let mut commands = None;
    let mut control_ids = None;
    for (language, restore, remove, saving, available, unavailable) in [
        (
            Language::English,
            "Restore default",
            "Remove binding",
            "Applied; saving bindings…",
            "Available",
            "Unavailable",
        ),
        (
            Language::German,
            "Standard wiederherstellen",
            "Belegung entfernen",
            "Angewendet; Belegungen werden gespeichert…",
            "Verfügbar",
            "Nicht verfügbar",
        ),
        (
            Language::English,
            "Restore default",
            "Remove binding",
            "Applied; saving bindings…",
            "Available",
            "Unavailable",
        ),
    ] {
        with_language(language, || {
            app.appearance_changed();
            assert_eq!(app.shortcuts.rows, rows);
            assert!(app.shortcuts.open && app.shortcuts.desktop);
            assert_eq!(desktop_shortcuts::detail(&rows[0]), saving);
            assert_eq!(desktop_shortcuts::status(&rows[0]), available);
            assert_eq!(desktop_shortcuts::status(&rows[1]), unavailable);
            assert_eq!(
                desktop_shortcuts::detail(&rows[1]),
                rows[1].save_error.as_deref().unwrap()
            );
            app.shortcuts.select(Some(1));
            let table = app.command_table();
            let actions: Vec<_> = table.commands.iter().map(|c| c.action).collect();
            assert_eq!(*commands.get_or_insert_with(|| actions.clone()), actions);
            assert!(table
                .commands
                .iter()
                .any(|command| command.name.ends_with(&rows[1].description)));

            assert!(shortcuts::layout(&app)
                .controls
                .iter()
                .any(|control| control.label == remove));
            app.shortcuts.select(Some(0));
            let placed = shortcuts::layout(&app);
            assert!(placed
                .controls
                .iter()
                .any(|control| control.label == restore));
            let inventory = inspect::inventory(&app, 4096);
            assert!(inventory.nodes_complete);
            let ids: Vec<_> = inventory
                .nodes
                .iter()
                .filter_map(|node| node.control_id.clone())
                .collect();
            assert_eq!(*control_ids.get_or_insert_with(|| ids.clone()), ids);
            for control in placed
                .controls
                .iter()
                .filter(|control| matches!(control.target, Target::ShortcutAction(..)))
            {
                let (x, y) = rect_centre(control.visible);
                assert_eq!(shortcuts::target(&app, x, y), Some(control.target));
                assert!(inventory.nodes.iter().any(|node| node.role == "button"
                    && node.label == control.label
                    && node.region
                        == seeddesk_app_drawing::widget::WidgetRegion::logical(control.visible)));
            }
            let frame = render_kept(&app);
            assert!(frame.bytes.iter().any(|pixel| *pixel != 0));
        });
    }
    assert_eq!(requests.get(), 0);
}
