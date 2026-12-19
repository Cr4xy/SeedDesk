use super::*;
use seeddesk_app_services::regional::{self, Language, Preferences};

#[test]
fn german_fun_rebuilds_every_label_but_keeps_control_ids_and_external_error() {
    let mut settings = Settings::new();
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
            assert_eq!(view.title, "Spaß");
            assert_eq!(
                view.rows.iter().map(|row| &row.id).collect::<Vec<_>>(),
                english.rows.iter().map(|row| &row.id).collect::<Vec<_>>()
            );
            // Every row the page words itself is worded in German; "Extras"
            // and "Propeller" are the same word in both.
            for (row, english) in view.rows.iter().zip(&english.rows) {
                if !["swing-extras-heading", "swing-feel-propeller"].contains(&row.id.as_str()) {
                    assert_ne!(row.label, english.label, "{} is not translated", row.id);
                }
            }
            assert_eq!(
                view.rows
                    .iter()
                    .find(|row| row.id == "swing-extras-heading")
                    .unwrap()
                    .label,
                "Extras"
            );
            for (id, label) in [
                ("pointer-heading", "Zeiger"),
                ("swing-heading", "Schwung"),
                ("swing", "Zeiger schwingen lassen"),
                ("swing-links", "Glieder"),
                ("swing-feel-heading", "Gefühl"),
                ("swing-feel-balanced", "Ausgewogen"),
                ("swing-feel-feather", "Feder"),
                ("swing-feel-rubber", "Gummi"),
                ("swing-feel-steel", "Stahl"),
                ("swing-feel-lead", "Blei"),
                ("swing-feel-clock", "Pendeluhr"),
                ("swing-feel-jelly", "Wackelpudding"),
                ("swing-weight", "Gewicht"),
                ("swing-return-force", "Rückstellkraft"),
                ("swing-air", "Luftwiderstand"),
                ("swing-gravity", "Schwerkraft"),
                ("swing-click-nod", "Nicken beim Klicken"),
                ("swing-scroll-spin", "Drehen beim Scrollen"),
                ("swing-edge-bounce", "Am Bildschirmrand abprallen"),
                ("companion-heading", "Begleiter"),
                ("companion", "Keimling anzeigen"),
                ("companion-size-normal", "Normale Größe"),
                ("companion-size-large", "Anderthalbmal so groß"),
                ("windows-heading", "Fenster"),
                ("window-swing-heading", "Pendeln am Griffpunkt"),
                ("window-swing", "Gezogene Fenster pendeln lassen"),
                ("window-swing-strength-gentle", "Sanft"),
                ("window-swing-strength-wild", "Stürmisch"),
                ("window-throw-heading", "Werfen"),
                ("window-throw", "Fenster werfen lassen"),
                ("window-throw-glide-far", "Weit"),
                ("keyboard-heading", "Tastatur"),
                ("typing-sparks-heading", "Funken beim Tippen"),
                ("typing-sparks", "Beim Tippen Funken sprühen lassen"),
                ("typing-sparks-combo", "Tippserien zählen"),
                ("refresh", "Aktualisieren"),
            ] {
                assert_eq!(
                    view.rows.iter().find(|row| row.id == id).unwrap().label,
                    label
                );
            }
            assert_eq!(view.notice.as_deref(), Some(external));
        },
    );
}
