//! Control skin selection for geometry and animation that theme files cannot express. Each control
//! kind defines its own variants and must fall back to [`STANDARD`].

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The variant every kind of control has: the painter SeedDesk drew it with
/// before skins existed.
pub const STANDARD: &str = "standard";

/// The skin variant a theme wants for each kind of control, by the kind's
/// name. A kind the theme does not name is drawn by its standard painter.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Skins(BTreeMap<String, String>);

impl Skins {
    #[must_use]
    pub fn standard() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn with(mut self, kind: &str, variant: &str) -> Self {
        self.0.insert(kind.to_owned(), variant.to_owned());
        self
    }

    /// Returns the theme's variant for `kind` if `knows` includes it, else [`STANDARD`]. Handles
    /// both omitted kinds and unknown variants from newer SeedDesk builds.
    #[must_use]
    pub fn variant<'a>(&self, kind: &str, knows: &[&'a str]) -> &'a str {
        self.chosen(kind, knows).unwrap_or(STANDARD)
    }

    /// Returns `Some(variant)` if the theme names a variant in `knows` (including explicit
    /// [`STANDARD`]), or `None` if omitted or unknown to this build.
    #[must_use]
    pub fn chosen<'a>(&self, kind: &str, knows: &[&'a str]) -> Option<&'a str> {
        self.0
            .get(kind)
            .and_then(|named| knows.iter().copied().find(|known| *known == named))
    }
}
