//! The Installations page's own English and German message catalog.
//! External helper output and commit metadata stay opaque and are never looked
//! up as catalog keys.

use seeddesk_app_services::regional;
use seeddesk_locale::messages::Catalog;

pub(super) static CATALOG: Catalog = Catalog::new(
    "settings-installations",
    include_str!("installations-en.json"),
    include_str!("installations-de.json"),
);

pub(super) fn text(key: &'static str) -> &'static str {
    regional::text(&CATALOG, key)
}

pub(super) fn format(key: &str, arguments: &[(&str, &str)]) -> String {
    regional::format_message(&CATALOG, key, arguments, None)
        .expect("validated installations page message and arguments")
}

#[cfg(test)]
mod tests {
    #[test]
    fn english_and_german_installations_catalogs_validate() {
        super::CATALOG.validate().unwrap();
    }
}
