//! The themes built into SeedDesk.

use super::{Scheme, Theme, ORIGINAL_NAME};
use std::sync::OnceLock;

/// One theme built into SeedDesk: the name a preference stores, and its file.
#[derive(Clone, Copy, Debug)]
pub struct Shipped {
    pub name: &'static str,
    pub file: &'static str,
}

/// Every theme SeedDesk ships, Original first (carried in every app so standalone apps still draw
/// them). [`carried`] returns this list everywhere except style-gallery draft fixtures; tests
/// enforce format, name, and readability.
pub const SHIPPED: &[Shipped] = &[
    Shipped {
        name: ORIGINAL_NAME,
        file: include_str!("../../../themes/original.json"),
    },
    // A calm light look of warm paper and dark ink, which keeps its own
    // accent: its surfaces were each given their own colour. Its windows
    // unroll from the top and burn away, rustling and crackling.
    Shipped {
        name: "paper",
        file: include_str!("../../../themes/paper.json"),
    },
    // A cold, luminous dark look of cyan light on deep blue-black, cut
    // corners and still scanlines, which keeps its own accent. Its windows
    // switch on and off as a tube's picture does.
    Shipped {
        name: "sci-fi",
        file: include_str!("../../../themes/sci-fi.json"),
    },
    // A cosy light look of cream, walnut and burnt orange, with its own
    // accent, whose windows plop onto the cushions and sink into the carpet.
    Shipped {
        name: "conversation-pit",
        file: include_str!("../../../themes/conversation-pit.json"),
    },
    // Afterglow pairs apricot and plum with a striped sunset over a lagoon.
    Shipped {
        name: "afterglow",
        file: include_str!("../../../themes/afterglow.json"),
    },
    // Obsidian Urushi lacquer mended with hammered molten gold, editorial
    // serif headings and koto singing-bowl sounds, keeping its own accent.
    Shipped {
        name: "kintsugi",
        file: include_str!("../../../themes/kintsugi.json"),
    },
    // Kōhaku pairs celadon and vermilion with a print of two circling koi.
    Shipped {
        name: "kohaku",
        file: include_str!("../../../themes/kohaku.json"),
    },
    // Luminous cathedral stained glass on deep midnight sapphire, with a
    // Gothic rose-window living background, leaded-glass chrome across every
    // surface, glass-harmonica chimes and its own jewel accent palette.
    Shipped {
        name: "vitrail",
        file: include_str!("../../../themes/vitrail.json"),
    },
    // A two-colour book with an illuminated initial and type that flows around windows.
    Shipped {
        name: "letterpress",
        file: include_str!("../../../themes/letterpress.json"),
    },
    // Woven sailcloth carries a pull from the grip to the free corners.
    Shipped {
        name: "sailcloth",
        file: include_str!("../../../themes/sailcloth.json"),
    },
    // An enamel instrument panel with mechanically linked window buttons.
    Shipped {
        name: "escapement",
        file: include_str!("../../../themes/escapement.json"),
    },
    // A tidal basin where windows displace water and waves meet the shore.
    Shipped {
        name: "tidepool",
        file: include_str!("../../../themes/tidepool.json"),
    },
    // A miniature railway crossing the hills at dusk, in enamel and copper.
    Shipped {
        name: "night-freight",
        file: include_str!("../../../themes/night-freight.json"),
    },
    // A cobalt blueprint measuring the clear spans between windows.
    Shipped {
        name: "drafting-room",
        file: include_str!("../../../themes/drafting-room.json"),
    },
    // A cut-paper heron stalking the amber shallows at dusk.
    Shipped {
        name: "lantern-theatre",
        file: include_str!("../../../themes/lantern-theatre.json"),
    },
    // A dark optical bench with a prism and polished window edges.
    Shipped {
        name: "spectrum",
        file: include_str!("../../../themes/spectrum.json"),
    },
    // A hand-tinted marine chart where two islands can share a sandbar.
    Shipped {
        name: "archipelago",
        file: include_str!("../../../themes/archipelago.json"),
    },
    // A magnetic instrument under glass with brass pivots and luminous iron.
    Shipped {
        name: "lodestone",
        file: include_str!("../../../themes/lodestone.json"),
    },
    // A walnut zither picked by the corner of a moving window.
    Shipped {
        name: "soundboard",
        file: include_str!("../../../themes/soundboard.json"),
    },
    // Three mineral strata settling on window ledges under smoked glass.
    Shipped {
        name: "hourglass",
        file: include_str!("../../../themes/hourglass.json"),
    },
    // A galloping fox cut into a strip of twilight.
    Shipped {
        name: "zoetrope",
        file: include_str!("../../../themes/zoetrope.json"),
    },
    // A lacquer loom weaves the exchanges of ordinary windows into silk.
    Shipped {
        name: "bobbin",
        file: include_str!("../../../themes/bobbin.json"),
    },
    // A citrus espalier reaching for daylight between the windows.
    Shipped {
        name: "orangery",
        file: include_str!("../../../themes/orangery.json"),
    },
    // An ink swift made of smaller birds above the last light on an estuary.
    Shipped {
        name: "murmuration",
        file: include_str!("../../../themes/murmuration.json"),
    },
    // Pearl studs and fitted walnut pieces across a dark writing desk.
    Shipped {
        name: "marquetry",
        file: include_str!("../../../themes/marquetry.json"),
    },
    // A clothbound lake atlas whose leaves gather against the next window.
    Shipped {
        name: "concertina",
        file: include_str!("../../../themes/concertina.json"),
    },
    // Carry a stencil over blue emulsion and rinse it to reveal the print.
    Shipped {
        name: "cyanotype",
        file: include_str!("../../../themes/cyanotype.json"),
    },
];

/// The themes a program carries, each parsed on first use: a file that could
/// not be read is nothing, and the tests refuse such a file before it ships.
pub(super) struct Carried {
    themes: Vec<Shipped>,
    parsed: Vec<OnceLock<Option<Theme>>>,
    draft: Option<&'static str>,
}

impl Carried {
    fn of(themes: Vec<Shipped>, draft: Option<&'static str>) -> Self {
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
        if theme.name == super::probe::NAME
            || theme
                .name
                .starts_with(crate::appearance::effect::GALLERY_PREFIX)
        {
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
/// draft where it ships once it is named there.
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
