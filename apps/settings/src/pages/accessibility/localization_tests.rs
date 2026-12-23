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
    settings.failures.refuse(Failure::External(external.into()));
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

/// Each group of answers is named, and stands one level under the section it belongs to, so the
/// page can be skimmed and a screen reader can jump through it.
#[test]
fn every_group_of_answers_has_a_heading_under_its_section() {
    use crate::test_support::{keep_form_at_every_size, outline};
    let mut settings = Settings::new();
    settings.aids = Some(Aids {
        screen_reader_installed: true,
        ..Aids::default()
    });
    settings.appearance = Some(Snapshot::default());
    let view = settings.view();
    let expected = [
        ("Screen reader", "heading-2"),
        ("Screen magnification", "heading-2"),
        ("What magnification follows", "heading-3"),
        ("Dwell clicking", "heading-2"),
        ("How long to rest", "heading-3"),
        ("How still to rest", "heading-3"),
        ("What the next rest does", "heading-3"),
        ("Typing", "heading-2"),
        ("Which keys to ignore", "heading-3"),
        ("Seeing the screen", "heading-2"),
        ("Pointer size", "heading-2"),
    ];
    let shown = outline(&view);
    assert_eq!(
        shown
            .iter()
            .map(|(label, role)| (label.as_str(), *role))
            .collect::<Vec<_>>(),
        expected
    );
    for (heading, first) in [
        ("zoom-follow-heading", "zoom-follow-pointer"),
        ("dwell-action-heading", "dwell-primary"),
        ("bounce-behavior-heading", "bounce-last"),
    ] {
        let at = |id: &str| view.rows.iter().position(|row| row.id == id).unwrap();
        assert_eq!(at(first), at(heading) + 1);
        assert_eq!(view.rows[at(heading)].indent, view.rows[at(first)].indent);
    }
    keep_form_at_every_size(&view);
    regional::with_preferences(
        &Preferences {
            language: Language::German,
            ..Preferences::default()
        },
        || {
            let view = settings.view();
            for ((german, _), (english, _)) in outline(&view).iter().zip(&shown) {
                assert_ne!(german, english);
            }
            keep_form_at_every_size(&view);
        },
    );
}
