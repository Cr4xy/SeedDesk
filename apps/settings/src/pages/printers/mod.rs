//! Printers: the print queues this machine has, the preferences this account
//! prints with, the jobs it has queued, and adding a printer through CUPS.

pub mod app;
pub mod drafts;
pub mod service;
pub mod test_page;
pub mod view;
pub(crate) use seeddesk_app_drawing::widget;

pub use app::PrintersPage;

use seeddesk_app_services::regional::{self, shared_translation, Catalog};

/// The words only this page says, beside the service pages' shared ones.
static CATALOG: Catalog = Catalog::new(
    "settings.printers",
    include_str!("locales/en.json"),
    include_str!("locales/de.json"),
)
.with_translations(&[
    ("fr", shared_translation!(include_str!("locales/fr.json"))),
    ("es", shared_translation!(include_str!("locales/es.json"))),
    (
        "pt_BR",
        shared_translation!(include_str!("locales/pt_BR.json")),
    ),
    ("it", shared_translation!(include_str!("locales/it.json"))),
    ("nl", shared_translation!(include_str!("locales/nl.json"))),
    ("pl", shared_translation!(include_str!("locales/pl.json"))),
    ("ru", shared_translation!(include_str!("locales/ru.json"))),
    ("uk", shared_translation!(include_str!("locales/uk.json"))),
    ("tr", shared_translation!(include_str!("locales/tr.json"))),
    (
        "zh_CN",
        shared_translation!(include_str!("locales/zh_CN.json")),
    ),
    ("ko", shared_translation!(include_str!("locales/ko.json"))),
    ("ja", shared_translation!(include_str!("locales/ja.json"))),
]);

fn text(key: &'static str) -> &'static str {
    regional::text(&CATALOG, key)
}

#[cfg(test)]
#[test]
fn the_pages_own_words_are_complete() {
    CATALOG.validate().unwrap();
}

#[cfg(test)]
use seeddesk_printing::test_support as printing_fixture;
