//! Separate Network business catalog; Language is the existing locale API.
//! The page follows the shared shell's initial and refreshed regional snapshot.

use seeddesk_app_services::regional::{shared_translation, Catalog as Messages, OwnedMessage};
use seeddesk_locale::Language;

#[derive(Clone, Copy)]
pub struct Catalog(pub Language);

// Spelled `Catalog::new` so `scripts/localization_catalogs.py` finds it.
pub static CATALOG: Messages = seeddesk_app_services::regional::Catalog::new(
    "settings.network-configuration",
    include_str!("network-business-en.json"),
    include_str!("network-business-de.json"),
)
.with_translations(&[
    (
        "fr",
        shared_translation!(include_str!("network-business-fr.json")),
    ),
    (
        "es",
        shared_translation!(include_str!("network-business-es.json")),
    ),
    (
        "pt_BR",
        shared_translation!(include_str!("network-business-pt_BR.json")),
    ),
    (
        "it",
        shared_translation!(include_str!("network-business-it.json")),
    ),
    (
        "nl",
        shared_translation!(include_str!("network-business-nl.json")),
    ),
    (
        "pl",
        shared_translation!(include_str!("network-business-pl.json")),
    ),
    (
        "ru",
        shared_translation!(include_str!("network-business-ru.json")),
    ),
    (
        "uk",
        shared_translation!(include_str!("network-business-uk.json")),
    ),
    (
        "tr",
        shared_translation!(include_str!("network-business-tr.json")),
    ),
    (
        "zh_CN",
        shared_translation!(include_str!("network-business-zh_CN.json")),
    ),
    (
        "ko",
        shared_translation!(include_str!("network-business-ko.json")),
    ),
    (
        "ja",
        shared_translation!(include_str!("network-business-ja.json")),
    ),
]);

pub fn owned(key: &'static str) -> OwnedMessage {
    OwnedMessage::new(&CATALOG, key, &[], None)
}

/// One of the page's own sentences, kept so that it follows a language change.
pub fn said(key: &'static str) -> crate::service_locale::DeferredText {
    owned(key).into()
}

impl Catalog {
    pub fn text(self, english: &str) -> String {
        CATALOG.validate().expect("Network business catalog");
        CATALOG
            .text(self.0, english)
            .map(str::to_owned)
            .unwrap_or_else(|_| english.to_owned())
    }

    /// A complete sentence with values in it. One too long to carry is left out of it whole.
    pub fn format(self, english: &str, arguments: &[(&str, &str)]) -> String {
        CATALOG
            .format(self.0, english, arguments, None)
            .or_else(|_| {
                let named: Vec<_> = arguments.iter().map(|(name, _)| (*name, "…")).collect();
                CATALOG.format(self.0, english, &named, None)
            })
            .expect("validated Network business message and arguments")
    }

    pub fn failure(self, error: &super::configuration::Failure) -> String {
        self.text(error.message())
    }

    pub fn progress(self, progress: &super::profile_state::Progress) -> Option<String> {
        use super::profile_state::Progress as P;
        Some(match progress {
            P::Idle => return None,
            P::Pending(_) => self.text("Waiting for NetworkManager…"),
            P::Succeeded => self.text("Saved state updated. Connecting is a separate action."),
            P::Failed(e) => self.failure(e),
            P::Requested(_) => self.text("Connection requested; waiting for confirmation…"),
            P::Connected(_) => self.text("Connected"),
            P::Disconnected(_) => self.text("Disconnected"),
        })
    }
}
