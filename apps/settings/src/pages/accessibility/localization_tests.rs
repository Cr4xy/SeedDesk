use super::*;
use seeddesk_app_services::regional::{self, Language, Preferences};

#[test]
fn german_accessibility_rebuilds_owned_labels_but_keeps_control_ids_and_external_error() {
    let mut settings = Settings::new();
    settings.aids = Some(Aids {
        screen_reader_installed: true,
        zoom: true,
        zoom_follow: ZoomFollow::TextCaret,
        zoom_tracking: ZoomTracking::Unavailable,
        ..Aids::default()
    });
    settings.appearance = Some(Snapshot::default());
    let external = "Provider {count}: Grüße 日本語";
    settings.error = Some(Failure::External(external.into()));
    let english = settings.view();
    regional::with_preferences(
        &Preferences {
            language: Language::German,
            ..Preferences::default()
        },
        || {
            let view = settings.view();
            assert_eq!(view.title, "Barrierefreiheit");
            assert_eq!(
                view.rows.iter().map(|row| &row.id).collect::<Vec<_>>(),
                english.rows.iter().map(|row| &row.id).collect::<Vec<_>>()
            );
            assert!(view
                .rows
                .iter()
                .any(|row| row.id == "sticky-keys" && row.label.contains("Einrastfunktion")));
            assert!(view
                .rows
                .iter()
                .any(|row| row.id == "bounce-1000" && row.label == "Innerhalb von 1 s"));
            for (id, label) in [
                ("zoom-follow-pointer", "Zeiger folgen"),
                ("zoom-follow-focus", "Tastaturfokus folgen"),
                ("zoom-follow-caret", "Textcursor folgen"),
                ("zoom-tracking", "Zuletzt abgefragt: Die Zielposition ist nicht verfügbar; die Vergrößerung folgt dem Zeiger."),
            ] {
                assert_eq!(view.rows.iter().find(|row| row.id == id).unwrap().label, label);
            }
            assert_eq!(view.notice.as_deref(), Some(external));
        },
    );
}
