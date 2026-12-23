//! The themes built into SeedDesk.

use super::{Scheme, Theme};
use std::sync::OnceLock;

/// One theme built into SeedDesk: the name a preference stores, and its file.
#[derive(Clone, Copy, Debug)]
pub struct Shipped {
    pub name: &'static str,
    pub file: &'static str,
}

/// Slice of `(relative_path, bytes)` sidecar entries carried by one packaged theme.
pub type ShippedBundleFiles = &'static [(&'static str, &'static [u8])];

// `SHIPPED` and `SHIPPED_BUNDLE_FILES`, which `build.rs` writes from what `themes/` holds.
include!(concat!(env!("OUT_DIR"), "/shipped_themes.rs"));

/// Sidecar bundle files (`(relative_path, bytes)`) auto-discovered from
/// `themes/<name>/` for built-in packaged themes, or an empty slice when the
/// theme carries no sidecar files.
#[must_use]
pub fn shipped_bundle_files(theme_name: &str) -> ShippedBundleFiles {
    SHIPPED_BUNDLE_FILES
        .iter()
        .find(|(name, _)| *name == theme_name)
        .map_or(&[], |(_, files)| *files)
}

/// Looks up one auto-discovered sidecar file inside `themes/<theme_name>/` by
/// its bundle-relative POSIX path, or `None` when absent.
#[must_use]
pub fn shipped_bundle_file(theme_name: &str, relative_path: &str) -> Option<&'static [u8]> {
    shipped_bundle_files(theme_name)
        .iter()
        .find(|(path, _)| *path == relative_path)
        .map(|(_, bytes)| *bytes)
}

/// The themes a program carries, each parsed on first use: a file that could
/// not be read is nothing, and the tests refuse such a file before it ships.
pub(super) struct Carried {
    themes: Vec<Shipped>,
    parsed: Vec<OnceLock<Option<Theme>>>,
    draft: Option<&'static str>,
}

impl Carried {
    pub(super) fn of(themes: Vec<Shipped>, draft: Option<&'static str>) -> Self {
        let parsed = std::iter::repeat_with(OnceLock::new)
            .take(themes.len())
            .collect();
        Self {
            themes,
            parsed,
            draft,
        }
    }

    pub(super) fn built_in() -> Self {
        Self::of(SHIPPED.to_vec(), None)
    }

    /// Returns these themes with `file` replacing its matching `SHIPPED` entry (or appended if
    /// new). Validated like a shipped file and rejected if it uses a name reserved by the style
    /// gallery.
    pub(super) fn with_draft(&self, file: &'static str) -> Result<Self, String> {
        let theme = Theme::parse(file)?;
        if theme.name == super::probe::NAME {
            return Err(format!(
                "The theme {:?} takes a name the style gallery keeps for the themes it generates.",
                theme.name
            ));
        }
        let mut themes = self.themes.clone();
        let index = match themes.iter().position(|shipped| shipped.name == theme.name) {
            Some(index) => {
                themes[index].file = file;
                index
            }
            None => {
                themes.push(Shipped {
                    name: Box::leak(theme.name.clone().into_boxed_str()),
                    file,
                });
                themes.len() - 1
            }
        };
        let carried = Self::of(themes, Some(file));
        let _ = carried.parsed[index].set(Some(theme));
        Ok(carried)
    }

    pub(super) fn themes(&self) -> &[Shipped] {
        &self.themes
    }

    fn parsed_at(&self, index: usize) -> Option<&Theme> {
        let shipped = self.themes[index];
        self.parsed[index]
            .get_or_init(|| {
                Theme::parse(shipped.file)
                    .ok()
                    .filter(|theme| theme.name == shipped.name)
            })
            .as_ref()
    }

    pub(super) fn named(&self, name: &str) -> Option<&Theme> {
        self.themes
            .iter()
            .position(|shipped| shipped.name == name)
            .and_then(|index| self.parsed_at(index))
    }
}

fn carried_here() -> &'static Carried {
    DRAFTED.get().unwrap_or_else(built_in)
}

/// Security controls must keep their built-in style even in a gallery
/// preview carrying a draft under the name of an existing theme.
pub(super) fn built_in() -> &'static Carried {
    static BUILT_IN: OnceLock<Carried> = OnceLock::new();
    BUILT_IN.get_or_init(Carried::built_in)
}

static DRAFTED: OnceLock<Carried> = OnceLock::new();

/// Every theme this program carries, in the order a person is offered them:
/// [`SHIPPED`], and in a style gallery fixture drawing a draft theme, that
/// draft in the place of the shipped theme it names, or after them all.
#[must_use]
pub fn carried() -> &'static [Shipped] {
    carried_here().themes()
}

/// Installs `file` as a runtime draft theme for style-gallery fixtures ([`probe::style_gallery`])
/// and returns its name. Allows at most one draft per process: repeating the same file is a no-op;
/// a different draft is rejected.
pub(super) fn carry_draft(file: String) -> Result<&'static str, String> {
    if let Some(carried) = DRAFTED.get() {
        return drafted_name(carried, &file);
    }
    let drafted = carried_here().with_draft(Box::leak(file.clone().into_boxed_str()))?;
    let name = drafted_name(DRAFTED.get_or_init(|| drafted), &file)?;
    // Draft adoption happens at gallery setup, before layout or painting.
    super::repository::adopt_available(std::sync::Arc::new(
        super::repository::AvailableThemes::default(),
    ));
    Ok(name)
}

fn drafted_name(carried: &'static Carried, file: &str) -> Result<&'static str, String> {
    let Some(draft) = carried.draft.filter(|draft| *draft == file) else {
        return Err("This program already draws another draft theme.".into());
    };
    Ok(carried
        .themes
        .iter()
        .find(|shipped| shipped.file == draft)
        .expect("a carried draft is among the themes")
        .name)
}

#[must_use]
pub fn named(name: &str) -> Option<Theme> {
    carried_here().named(name).cloned()
}

pub fn shipped<R>(name: &str, read: impl FnOnce(&Theme) -> R) -> Option<R> {
    carried_here().named(name).map(read)
}

#[must_use]
pub fn scheme_of(name: &str) -> Option<Scheme> {
    shipped(name, |theme| theme.scheme)
}

/// Original, which every build carries and the tests hold to the values its
/// surfaces were drawn with before themes existed.
pub(super) fn original() -> &'static Theme {
    carried_here()
        .parsed_at(0)
        .expect("themes/original.json is Original; the theme tests refuse any other file")
}

#[cfg(test)]
mod tests {
    use super::super::ORIGINAL_NAME;
    use super::*;

    #[test]
    fn carried_parses_each_shipped_theme_only_when_requested() {
        let carried = Carried::built_in();
        assert_eq!(carried.parsed.len(), SHIPPED.len());
        assert!(
            carried.parsed.iter().all(|slot| slot.get().is_none()),
            "building the table parses no theme eagerly"
        );
        let original = carried.named(ORIGINAL_NAME).expect("Original parses");
        assert_eq!(original.name, ORIGINAL_NAME);
        assert!(carried.parsed[0].get().is_some());
        assert!(
            carried.parsed[1..].iter().all(|slot| slot.get().is_none()),
            "reading Original leaves every other shipped theme unparsed"
        );
        let paper_index = SHIPPED
            .iter()
            .position(|shipped| shipped.name == "paper")
            .expect("Paper ships");
        assert_eq!(carried.named("paper").expect("Paper parses").name, "paper");
        for (index, slot) in carried.parsed.iter().enumerate() {
            assert_eq!(
                slot.get().is_some(),
                index == 0 || index == paper_index,
                "only requested slots are initialized (slot {index})"
            );
        }
        let drafted = carried
            .with_draft(SHIPPED[paper_index].file)
            .expect("Paper's file is a valid draft");
        for (index, slot) in drafted.parsed.iter().enumerate() {
            assert_eq!(
                slot.get().is_some(),
                index == paper_index,
                "with_draft pre-populates only the draft's slot (slot {index})"
            );
        }
    }
}
