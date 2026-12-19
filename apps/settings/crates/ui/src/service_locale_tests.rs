use super::*;
use seeddesk_locale::Language;

#[test]
fn catalogs_cover_the_same_named_arguments_and_plural_forms() {
    CATALOG.validate().unwrap();
    in_language(Language::German, || {
        assert_eq!(plural("device.count", 1, &[("count", "1")]), "1 Gerät");
        assert_eq!(plural("device.count", 2, &[("count", "2")]), "2 Geräte");
        assert_eq!(text("Save and connect"), "Speichern und verbinden");
    });
}

#[test]
fn deferred_status_changes_language_and_keeps_opaque_arguments() {
    let raw = "Save {detail} Netzwerk\nä 🦀";
    let mut value = in_language(Language::English, || {
        deferred(
            "Printer {name} was removed from the system.",
            &[("name", raw)],
        )
    });
    in_language(Language::German, || {
        value.refresh();
        assert_eq!(
            value.as_str(),
            format!("Der Drucker {raw} wurde aus dem System entfernt.")
        );
    });
    in_language(Language::English, || {
        value.refresh();
        assert_eq!(
            value.as_str(),
            format!("Printer {raw} was removed from the system.")
        );
    });
}

#[test]
fn arbitrary_service_detail_stays_outside_bounded_interpolation() {
    let raw = "{detail} Gerätefehler\n".repeat(700);
    let value = in_language(Language::English, || {
        with_detail("Could not complete the network request.", raw.clone())
    });
    let german = value.for_language(Language::German);
    assert_eq!(
        german,
        format!("Die Netzwerkanfrage konnte nicht abgeschlossen werden. {raw}")
    );
    let mut status = seeddesk_app_widgets::status_line::Status::new();
    in_language(Language::German, || {
        say(
            &mut status,
            value,
            seeddesk_app_widgets::status_line::Tone::Trouble,
        );
        assert_eq!(
            status.text(),
            format!("Die Netzwerkanfrage konnte nicht abgeschlossen werden.\n{raw}")
        );
        assert_eq!(status.owned_source().unwrap().1.as_bytes(), raw.as_bytes());
    });
    in_language(Language::English, || {
        status.refresh_language().unwrap();
        assert!(status.text().ends_with(&raw));
    });
}

#[test]
fn composed_context_relocalizes_nested_heading_and_keeps_unbounded_detail() {
    let raw = "  Save {reason} 🦀\nä\n".repeat(700);
    let mut value = in_language(Language::English, || {
        composed(
            "{operation} {reason}",
            &[
                ("operation", deferred("Could not join that network.", &[])),
                (
                    "reason",
                    with_detail("NetworkManager is not running.", raw.clone()),
                ),
            ],
        )
    });
    let original = value.clone();
    in_language(Language::German, || {
        value.refresh();
        assert_eq!(value.as_str(), format!("Die Verbindung zu diesem Netzwerk konnte nicht hergestellt werden. NetworkManager läuft nicht. {raw}"));
        assert_eq!(
            value, original,
            "presentation does not change message identity"
        );
    });
    in_language(Language::English, || {
        value.refresh();
        assert_eq!(
            value.as_str(),
            format!("Could not join that network. NetworkManager is not running. {raw}")
        );
    });
}

#[test]
fn raw_and_owned_wording_never_share_state_identity() {
    let owned = in_language(Language::English, || deferred("Saved.", &[]));
    let raw: DeferredText = "Saved.".into();
    assert_eq!(owned.as_str(), raw.as_str());
    assert_ne!(owned, raw);
    let original = owned.clone();
    let mut translated = owned;
    in_language(Language::German, || translated.refresh());
    assert_eq!(translated, original);
    assert_eq!(raw, DeferredText::from("Saved."));
    assert_ne!(raw, DeferredText::from("Saved. "));
}

#[test]
fn raw_fallback_uses_utf8_byte_bounds_and_keeps_a_live_descriptor() {
    let bounded = "ä".repeat(2048);
    let oversized = format!("{bounded}🦀");
    let mut ordinary = in_language(Language::English, || {
        deferred_with_raw_fallback("Open {label}", "label", &bounded, "Open:")
    });
    let mut fallback = in_language(Language::English, || {
        deferred_with_raw_fallback("Open {label}", "label", &oversized, "Open:")
    });
    assert_eq!(ordinary.as_str(), format!("Open {bounded}"));
    assert_eq!(fallback.as_str(), format!("Open: {oversized}"));
    in_language(Language::German, || {
        ordinary.refresh();
        fallback.refresh();
        assert_eq!(ordinary.as_str(), format!("{bounded} öffnen"));
        assert_eq!(fallback.as_str(), format!("Öffnen: {oversized}"));
    });
    in_language(Language::English, || {
        fallback.refresh();
        assert_eq!(
            fallback.as_str().as_bytes(),
            format!("Open: {oversized}").as_bytes()
        );
    });
}

#[test]
fn raw_fallback_does_not_mask_catalog_programming_errors_or_reveal_values() {
    let raw = "opaque provider credential ä 🦀";
    for language in [Language::English, Language::German] {
        for (key, name) in [("missing.test.key", "label"), ("Open {label}", "wrong")] {
            let error = in_language(language, || {
                std::panic::catch_unwind(|| deferred_with_raw_fallback(key, name, raw, "Open:"))
                    .unwrap_err()
            });
            let diagnostic = error.downcast_ref::<String>().unwrap();
            assert_eq!(
                diagnostic,
                &format!("invalid Settings service message settings.services:{key}")
            );
            assert!(!diagnostic.contains(raw));
        }
    }
}

#[test]
fn worker_descriptors_render_nested_headings_and_keep_raw_detail_and_retry_identity() {
    use seeddesk_locale::{
        message_value::{self as value, RetryDisposition},
        Language,
    };
    let raw = "opaque service text";
    let source = value::composed(
        "{operation} {reason}",
        &[
            (
                "operation",
                value::deferred("Could not look for networks.", &[]),
            ),
            (
                "reason",
                value::deferred("The machine gave no reason.", &[]).with_raw_detail(raw),
            ),
        ],
    )
    .with_disposition(RetryDisposition::Interrupted);
    let bound = super::DeferredText::from(source);
    let german = bound.for_language(Language::German);
    assert!(german.starts_with("Die Netzwerksuche"));
    assert_eq!(german.matches(raw).count(), 1);
    let roundtrip: value::MessageValue = bound.into();
    assert_eq!(roundtrip.disposition, RetryDisposition::Interrupted);
    assert!(roundtrip.key.is_some());
    assert_eq!(
        roundtrip.as_str(),
        "Could not look for networks. The machine gave no reason. opaque service text"
    );
}
