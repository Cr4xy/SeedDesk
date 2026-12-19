use crate::test_support::{analyse, plain_app, test_window_with};
use seeddesk_app_services::regional::{self, Language, Preferences, Region};
use seeddesk_app_window::shell::Window;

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
fn german_history_and_errors_refresh_without_changing_expressions_or_copied_answers() {
    let mut app = plain_app("2=2");
    assert!(app.run_table_command(0));
    crate::app::type_in(&mut app, "1.5+2.25");
    let copied = app.analysis.recordable().unwrap();
    assert!(app.run_table_command(0));
    crate::app::type_in(&mut app, "1.5+2.25");
    let mut window = test_window_with(
        app,
        Window::new("Calculator", 800, 620),
        crate::session::Recovery::none(),
    );
    let refused = analyse("1 +");
    regional::with_preferences(&german(), || {
        window.regional_changed(true);
        let app = &window.app().app;
        assert_eq!(window.title(), "Rechner");
        assert_eq!(app.line.text(), "1.5+2.25");
        assert_eq!(app.analysis.recordable().unwrap(), copied);
        assert_eq!(app.history[0].answer, "true");
        assert_eq!(app.history[0].shown_answer(), "wahr");
        assert_eq!(app.history[1].answer, "3.75e0");
        assert_eq!(app.history[1].shown_answer(), "3,75");
        assert!(app
            .command_table()
            .commands
            .iter()
            .any(|command| command.name.contains("Berechnung")));
        assert_eq!(
            refused.answer(),
            "Die Berechnung endet, bevor sie einen Ausdruck angibt"
        );
        let layout = crate::layout::of(app.width, app.height, &app.keypad_split);
        assert!(layout.window.width > 0);
    });
    regional::with_preferences(&Preferences::default(), || {
        window.regional_changed(true);
        assert_eq!(
            refused.answer(),
            "The calculation stops before it says what to work out"
        );
        assert_eq!(window.app().app.history[0].shown_answer(), "true");
        assert_eq!(window.app().app.line.text(), "1.5+2.25");
        assert_eq!(window.app().app.analysis.recordable().unwrap(), copied);
    });
}

#[test]
fn a_long_identifier_keeps_the_owned_refusal_and_input_across_language_changes() {
    let name = "unknown".repeat(700);
    let app = plain_app(&name);
    regional::with_preferences(&german(), || {
        assert!(app.analysis.answer().starts_with("Dieser Rechner kennt"));
        assert!(app.analysis.answer().ends_with(&name));
        assert_eq!(app.line.text().as_bytes(), name.as_bytes());
    });
    regional::with_preferences(&Preferences::default(), || {
        assert!(app
            .analysis
            .answer()
            .starts_with("This calculator does not know"));
        assert!(app.analysis.answer().ends_with(&name));
        assert_eq!(app.line.text().as_bytes(), name.as_bytes());
    });
}

#[test]
fn a_derivative_refusal_keeps_its_owned_reason_and_expression() {
    let input = "diff(gamma(x), x)";
    let app = plain_app(input);
    regional::with_preferences(&german(), || {
        assert!(app.analysis.answer().contains("Ableitung von gamma"));
        assert_eq!(app.line.text(), input);
    });
    regional::with_preferences(&Preferences::default(), || {
        assert_eq!(
            app.analysis.answer(),
            "The derivative of gamma is not one this calculator works out"
        );
        assert_eq!(app.line.text(), input);
    });
}
