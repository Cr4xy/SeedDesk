//! Owned Mutator panel chrome. Request bodies, IDs and external values enter
//! only as opaque named arguments; none is looked up as a message key.
use crate::notice::Notice;
use seeddesk_locale::{
    messages::{Catalog, OwnedMessage},
    presentation,
};

pub static CATALOG: Catalog = Catalog::new(
    "mutator-panels",
    include_str!("panels-en.json"),
    include_str!("panels-de.json"),
);

pub fn text(key: &'static str) -> &'static str {
    CATALOG.static_text(presentation::preferences().language, key)
}

/// Retain an owned refusal for the navigation notice band. Its language is
/// selected only when it is displayed; arguments remain opaque.
pub fn message(key: &'static str, arguments: &[(&str, &str)]) -> OwnedMessage {
    OwnedMessage::new(&CATALOG, key, arguments, None)
}

pub fn notice(key: &'static str, arguments: &[(&str, &str)], detail: Option<String>) -> Notice {
    notice_with_heading(key, arguments, detail, "external.message_details")
}

/// The fallback is a complete caption supplied by the owned call site. Values
/// exceeding Catalog bounds are kept separately, rather than put into grammar
/// slots as a replacement word.
pub fn notice_with_heading(
    key: &'static str,
    arguments: &[(&str, &str)],
    detail: Option<String>,
    fallback_heading: &'static str,
) -> Notice {
    let source = message(key, arguments);
    let result = match &detail {
        Some(detail) => Notice::with_detail_block(source, detail.clone()),
        None => Notice::owned(source),
    };
    match result {
        Ok(notice) => notice,
        Err(error) if exceeds_message_bounds(&error) => {
            let opaque = opaque_details(arguments, detail.as_deref());
            Notice::with_detail_block(message(fallback_heading, arguments), opaque)
                .expect("validated Mutator fallback heading")
        }
        Err(error) => panic!("invalid Mutator panel message {key}: {error}"),
    }
}

/// Check the explicit normal or overflow descriptor for the same origin and
/// original arguments. The fallback heading uses no argument slots, but keeps
/// those opaque values in its identity so retry cleanup remains exact.
pub fn is_notice_source(
    notice: &Notice,
    key: &'static str,
    arguments: &[(&str, &str)],
    fallback_heading: &'static str,
) -> bool {
    notice.is_owned_message(&message(key, arguments))
        || notice.is_owned_message(&message(fallback_heading, arguments))
}

fn exceeds_message_bounds(error: &str) -> bool {
    error.ends_with("Message argument is too long") || error.ends_with("Message is too long")
}

fn opaque_details(arguments: &[(&str, &str)], detail: Option<&str>) -> String {
    arguments
        .iter()
        .map(|(_, value)| *value)
        .chain(detail)
        .collect::<Vec<_>>()
        .join("\n\n")
}

pub fn format(key: &str, arguments: &[(&str, &str)]) -> String {
    render(key, arguments, None, "external.message_details")
}

pub fn format_with_heading(
    key: &str,
    arguments: &[(&str, &str)],
    fallback_heading: &'static str,
) -> String {
    render(key, arguments, None, fallback_heading)
}

pub fn plural(key: &str, count: u64, arguments: &[(&str, &str)]) -> String {
    render(key, arguments, Some(count), "external.message_details")
}

fn render(
    key: &str,
    arguments: &[(&str, &str)],
    count: Option<u64>,
    fallback_heading: &'static str,
) -> String {
    let language = presentation::preferences().language;
    match CATALOG.format(language, key, arguments, count) {
        Ok(text) => text,
        Err(error) if exceeds_message_bounds(&error) => {
            let mut text = CATALOG.static_text(language, fallback_heading).to_owned();
            text.push_str("\n\n");
            text.push_str(&opaque_details(arguments, None));
            text
        }
        Err(error) => panic!("invalid Mutator panel message {key}: {error}"),
    }
}

pub fn count(key: &str, count: u64) -> String {
    plural(key, count, &[("count", &count.to_string())])
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_locale::{Language, Preferences};

    #[test]
    fn panel_catalog_validates_and_keeps_named_values_opaque() {
        CATALOG.validate().unwrap();
        let opaque = "Save {count}\n/home/user/Datei.txt · <prompt> Ö\u{301}";
        for language in [Language::English, Language::German] {
            let label = CATALOG
                .format(language, "p0716", &[("value0", opaque)], None)
                .unwrap();
            assert!(label.ends_with(opaque));
            assert_eq!(
                label.as_bytes()[label.len() - opaque.len()..],
                *opaque.as_bytes()
            );
        }
        presentation::with_preferences(
            &Preferences {
                language: Language::German,
                ..Preferences::default()
            },
            || {
                assert_eq!(text("p0729"), "Einmal teilen");
                assert_eq!(count("account.resets", 1), "1 angesparte Zurücksetzung");
                assert_eq!(count("account.resets", 2), "2 angesparte Zurücksetzungen");
            },
        );
    }

    #[test]
    fn oversized_external_detail_is_shown_separately_without_changing_bytes() {
        let detail = "Save {count} Ö\u{301}\n/home/External.txt\n".repeat(512);
        presentation::with_preferences(
            &Preferences {
                language: Language::German,
                ..Preferences::default()
            },
            || {
                let message = format_with_heading(
                    "p0716",
                    &[("value0", &detail)],
                    "consent.request_reason_heading",
                );
                assert!(message.starts_with("Grund der Anfrage:\n\n"));
                assert!(message.ends_with(&detail));
                assert_eq!(
                    &message.as_bytes()[message.len() - detail.len()..],
                    detail.as_bytes()
                );
            },
        );
    }

    #[test]
    fn retained_panel_refusal_renders_in_the_current_language_with_opaque_detail() {
        let label = "English host detail: Save {value0} /home/External.txt";
        let refusal = message("settings.error.rename", &[("label", label)]);
        assert_eq!(
            refusal.render(Language::English).unwrap(),
            format!("Could not store the name for {label}")
        );
        assert_eq!(
            refusal.render(Language::German).unwrap(),
            format!("Der Name für {label} konnte nicht gespeichert werden")
        );
    }

    #[test]
    fn length_refusals_say_too_long_without_counting_bytes() {
        for key in [
            "field.error.001",
            "field.error.009",
            "dialog.error.app_title_limit",
            "dialog.error.app_description_limit",
        ] {
            for (language, too_long) in [
                (Language::English, "too long"),
                (Language::German, "zu lang"),
            ] {
                let text = CATALOG.text(language, key).unwrap();
                assert!(text.contains(too_long), "{key}: {text}");
                assert!(
                    !text.chars().any(|c| c.is_ascii_digit() || c == '{')
                        && !text.to_lowercase().contains("byte"),
                    "{key}: {text}"
                );
            }
        }
    }

    #[test]
    #[should_panic(expected = "invalid Mutator panel message settings.error.rename")]
    fn a_missing_bounded_placeholder_is_a_programmer_error() {
        let _ = notice("settings.error.rename", &[], None);
    }
}
