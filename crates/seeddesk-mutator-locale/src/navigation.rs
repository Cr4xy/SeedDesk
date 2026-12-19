//! Mutator-owned navigation messages. Conversation text and diagnostic values
//! never enter the catalog as keys; templates only interpolate them unchanged.
use seeddesk_locale::{messages::Catalog, presentation, Preferences, Reply, Request};
use std::time::Duration;

pub static CATALOG: Catalog = Catalog::new(
    "mutator-navigation",
    include_str!("navigation-en.json"),
    include_str!("navigation-de.json"),
);

pub fn text(key: &str) -> &'static str {
    CATALOG.static_text(presentation::preferences().language, key)
}

pub fn format_message(key: &str, args: &[(&str, &str)]) -> String {
    CATALOG
        .format(presentation::preferences().language, key, args, None)
        .expect("validated Mutator navigation message")
}

pub fn plural_message(key: &str, count: u64, args: &[(&str, &str)]) -> String {
    CATALOG
        .plural(presentation::preferences().language, key, count, args)
        .expect("validated Mutator navigation plural message")
}

/// A gate duration in the compact units shared by its live status and its
/// finished lifecycle bubble.
pub fn gate_elapsed_label(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    let hours = seconds / 3_600;
    let minutes = seconds % 3_600 / 60;
    let seconds = seconds % 60;
    if hours > 0 {
        format_message(
            "duration.hms",
            &[
                ("hours", &hours.to_string()),
                ("minutes", &format!("{minutes:02}")),
                ("seconds", &format!("{seconds:02}")),
            ],
        )
    } else if minutes > 0 {
        format_message(
            "duration.ms",
            &[
                ("minutes", &minutes.to_string()),
                ("seconds", &format!("{seconds:02}")),
            ],
        )
    } else {
        format_message("duration.seconds", &[("seconds", &seconds.to_string())])
    }
}

/// Call only from the shared presentation session worker, never from a painter.
pub fn read_preferences() -> Option<Preferences> {
    let body = serde_json::to_vec(&Request {
        service: "locale".into(),
        version: 1,
        change: None,
    })
    .ok()?;
    // SAFETY: geteuid has no pointer arguments or preconditions.
    let uid = unsafe { libc::geteuid() };
    let answer = seeddesk_core::desktop_service::call(
        &seeddesk_core::desktop_service::socket_path(uid),
        &body,
        None,
        None,
        Duration::from_millis(250),
    )
    .ok()?;
    match serde_json::from_slice(&answer).ok()? {
        Reply::Preferences {
            version: 1,
            preferences,
        } => Some(preferences),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn navigation_catalogs_cover_the_same_complete_messages() {
        CATALOG
            .validate()
            .expect("complete English/German navigation catalogs");
    }

    #[test]
    fn vm_shutdown_notices_and_app_size_heading_use_plain_words() {
        for language in [
            seeddesk_locale::Language::English,
            seeddesk_locale::Language::German,
        ] {
            for key in [
                "notice.this_chat_s_vm_is_already_shutting_down_its_slot_c71769",
                "notice.the_selected_chats_vms_are_already_shutting_down_126988",
            ] {
                let text = CATALOG.text(language, key).unwrap();
                let lowered = text.to_lowercase();
                for jargon in ["slot", "platz", "plätze", "qemu"] {
                    assert!(!lowered.contains(jargon), "{key}: {text}");
                }
            }
            let heading = CATALOG.text(language, "Large app files").unwrap();
            let lowered = heading.to_lowercase();
            assert!(
                !lowered.contains("payload") && !lowered.contains("paket"),
                "{heading}"
            );
        }
    }
}
