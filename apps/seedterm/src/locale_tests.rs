use crate::test_support::{pane_app, test_window};
use seeddesk_app_services::regional::{self, Language, Preferences, Region};
fn german() -> Preferences {
    Preferences {
        language: Language::German,
        language_selected: true,
        region: Some(Region::Germany),
        ..Preferences::default()
    }
}
#[test]
fn catalog_is_complete() {
    crate::locale::CATALOG.validate().unwrap();
}

#[test]
fn german_close_dialog_refresh_preserves_pty_title_and_output() {
    let mut window = test_window();
    let content = "Memory Calculate Save Straße 東京";
    window.with(|terminal, _| {
        let app = &mut terminal.panes[0].app;
        app.tabs[0].screen.feed(content.as_bytes());
        app.tabs[0].screen.title = Some("Close Memory /tmp/a.txt".into());
        app.tabs[0].pretend_running = Some("Save --raw=$PATH".into());
        app.request_close_tab(0);
    });
    let original = window.app().panes[0].app.tabs[0]
        .screen
        .line(0)
        .unwrap()
        .text(0, content.chars().count());
    window.with(|terminal, _| {
        terminal.panes[0].app.tabs[0].pretend_running = Some("changed foreground task".into())
    });
    regional::with_preferences(&german(), || {
        window.regional_changed(true);
        let app = &window.app().panes[0].app;
        assert_eq!(
            app.tabs[0].screen.title.as_deref(),
            Some("Close Memory /tmp/a.txt")
        );
        assert_eq!(
            app.tabs[0]
                .screen
                .line(0)
                .unwrap()
                .text(0, content.chars().count()),
            original
        );
        let question = app.confirm.as_ref().unwrap();
        assert!(
            question.question.contains("schließen"),
            "{}",
            question.question
        );
        assert!(question.detail.contains("Save --raw=$PATH"));
        assert_eq!(crate::layout::answers()[0].label, "Geöffnet lassen");
        let layout = crate::layout::compute(app);
        assert!(layout.window.width > 0);
        let commands = app.command_table();
        assert_eq!(commands.get(1).unwrap().name, "Neuer Tab");
        assert_eq!(commands.get(2).unwrap().name, "Tab schließen");
        assert!(!commands.get(1).unwrap().enabled);
        assert!(window.title().contains("Close Memory /tmp/a.txt"));
    });
    regional::with_preferences(&Preferences::default(), || {
        window.regional_changed(true);
        let app = pane_app(&window);
        assert_eq!(app.command_table().get(1).unwrap().name, "New tab");
        assert!(app.confirm.as_ref().unwrap().question.contains("Close"));
        assert_eq!(
            app.tabs[0].screen.title.as_deref(),
            Some("Close Memory /tmp/a.txt")
        );
    });
}

#[test]
fn long_pty_names_keep_complete_close_instruction_and_live_opaque_detail() {
    let mut window = test_window();
    let title = "Opaque Memory 東京".repeat(400);
    let program = "opaque-save --data={Memory}".repeat(200);
    window.with(|terminal, _| {
        let app = &mut terminal.panes[0].app;
        app.tabs[0].screen.title = Some(title.clone());
        app.tabs[0].screen.feed(b"Save Memory untouched\r\n");
        app.tabs[0].pretend_running = Some(program.clone());
        app.request_close_tab(0);
    });
    regional::with_preferences(&german(), || {
        window.regional_changed(true);
        let app = &window.app().panes[0].app;
        let confirm = app.confirm.as_ref().unwrap();
        assert!(confirm.question.starts_with("Möchten Sie diesen Reiter"));
        assert!(confirm.question.ends_with(&title));
        assert!(confirm.detail.contains("wird es beendet"));
        assert!(confirm.detail.ends_with(&program));
        assert_eq!(app.tabs[0].screen.title.as_deref(), Some(title.as_str()));
        assert!(app
            .command_table()
            .commands
            .iter()
            .any(|command| command.name.contains(&title)));
    });
    regional::with_preferences(&Preferences::default(), || {
        window.regional_changed(true);
        let confirm = window.app().panes[0].app.confirm.as_ref().unwrap();
        assert!(confirm.question.starts_with("Close this tab?"));
        assert!(confirm.detail.contains("Closing the tab ends it."));
        assert!(confirm.detail.ends_with(&program));
    });
}
