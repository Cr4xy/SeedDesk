//! English/German emoji catalog (data/emoji/README.md) compiled in and lazily parsed into borrowed
//! slices on first access; no copies are allocated and unused callers pay only binary size.
use std::sync::OnceLock;

const TABLE: &str = include_str!("../data/emoji/emoji.tsv");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Emoji {
    /// The fully-qualified sequence, ready to type.
    pub text: &'static str,
    /// Its place in [`Catalog::groups`].
    pub group: usize,
    /// A skin-tone variant of another entry. A keyboard lists the base and
    /// offers its tones when they are asked for by name.
    pub toned: bool,
    pub english: Names,
    pub german: Names,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Names {
    pub name: &'static str,
    /// `|`-separated search words beside the name; empty for a skin-tone
    /// variant, whose name carries its base's words.
    pub keywords: &'static str,
}

impl Names {
    pub fn keywords(&self) -> impl Iterator<Item = &'static str> {
        self.keywords.split('|').filter(|word| !word.is_empty())
    }
}

#[derive(Debug)]
pub struct Catalog {
    /// Unicode's English group names, in order: "Smileys & Emotion" first.
    pub groups: Vec<&'static str>,
    pub emoji: Vec<Emoji>,
}

pub fn catalog() -> &'static Catalog {
    static CATALOG: OnceLock<Catalog> = OnceLock::new();
    CATALOG.get_or_init(|| parse(TABLE))
}

fn parse(table: &'static str) -> Catalog {
    let mut lines = table.lines();
    let groups = lines
        .next()
        .and_then(|header| header.strip_prefix("# "))
        .map(|header| header.split('|').collect())
        .unwrap_or_default();
    let emoji = lines
        .filter_map(|line| {
            let mut fields = line.split('\t');
            let group = fields.next()?.parse().ok()?;
            let toned = fields.next()? == "1";
            let text = fields.next()?;
            let english = Names {
                name: fields.next()?,
                keywords: fields.next()?,
            };
            let german = Names {
                name: fields.next()?,
                keywords: fields.next()?,
            };
            Some(Emoji {
                text,
                group,
                toned,
                english,
                german,
            })
        })
        .collect();
    Catalog { groups, emoji }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_reads_whole_and_in_unicode_order() {
        let catalog = catalog();
        assert_eq!(catalog.groups.len(), 9);
        assert_eq!(catalog.groups[0], "Smileys & Emotion");
        assert_eq!(catalog.groups[8], "Flags");
        // Every line of the table is an entry: none was dropped as malformed.
        assert_eq!(catalog.emoji.len(), TABLE.lines().count() - 1);
        let first = catalog.emoji[0];
        assert_eq!(first.text, "😀");
        assert_eq!(first.english.name, "grinning face");
        assert_eq!(first.german.name, "grinsendes Gesicht");
        assert!(first.german.keywords().any(|word| word == "lachen"));
        assert!(catalog
            .emoji
            .iter()
            .all(|emoji| emoji.group < catalog.groups.len()
                && !emoji.text.is_empty()
                && !emoji.english.name.is_empty()
                && !emoji.german.name.is_empty()));
    }

    #[test]
    fn skin_tones_are_variants_named_after_their_base() {
        let catalog = catalog();
        let toned = catalog
            .emoji
            .iter()
            .find(|emoji| emoji.text == "👍🏽")
            .unwrap();
        assert!(toned.toned);
        assert_eq!(toned.english.name, "thumbs up: medium skin tone");
        assert_eq!(toned.english.keywords().count(), 0);
        let base = catalog
            .emoji
            .iter()
            .find(|emoji| emoji.text == "👍")
            .unwrap();
        assert!(!base.toned);
        assert!(catalog.emoji.iter().filter(|emoji| !emoji.toned).count() > 1800);
    }
}
