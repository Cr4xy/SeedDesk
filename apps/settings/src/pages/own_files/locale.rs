//! English and German message catalog for the "Access to SeedDesk's files" page.

use seeddesk_app_services::regional;
use seeddesk_locale::messages::Catalog;

pub(super) static CATALOG: Catalog = Catalog::new(
    "settings-own-files",
    include_str!("own-files-en.json"),
    include_str!("own-files-de.json"),
);

pub(super) fn text(key: &'static str) -> &'static str {
    regional::text(&CATALOG, key)
}

#[cfg(test)]
mod tests {
    #[test]
    fn english_and_german_own_files_catalogs_validate() {
        super::CATALOG.validate().unwrap();
    }
}
