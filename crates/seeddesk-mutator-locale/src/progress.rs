//! Owned progress caption for ordered disk transactions.

/// An explicit owned progress caption. Stable transaction keys stay separate.
#[derive(Clone, Copy)]
pub struct ProgressLabel {
    catalog: Option<&'static seeddesk_locale::messages::Catalog>,
    key: &'static str,
}

impl ProgressLabel {
    pub const fn owned(
        catalog: &'static seeddesk_locale::messages::Catalog,
        key: &'static str,
    ) -> Self {
        Self {
            catalog: Some(catalog),
            key,
        }
    }

    pub const fn navigation(key: &'static str) -> Self {
        Self::owned(&crate::navigation::CATALOG, key)
    }

    pub const fn silent() -> Self {
        Self {
            catalog: None,
            key: "",
        }
    }

    pub fn text(self) -> &'static str {
        self.catalog.map_or("", |catalog| {
            catalog.static_text(
                seeddesk_locale::presentation::preferences().language,
                self.key,
            )
        })
    }

    pub fn is_empty(self) -> bool {
        self.catalog.is_none()
    }
}

impl PartialEq for ProgressLabel {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key
            && match (self.catalog, other.catalog) {
                (None, None) => true,
                (Some(left), Some(right)) => std::ptr::eq(left, right),
                _ => false,
            }
    }
}

impl Eq for ProgressLabel {}
