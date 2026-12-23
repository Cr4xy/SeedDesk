//! Renderer-independent file-chooser filter and save-name rules shared by desktop and repository
//! apps. Deliberately excludes directory access and path-grant authority, which each surface
//! enforces separately.

use crate::file_glob;
use crate::mime_database::MimeDatabase;

/// Where media types are looked up. Asked for only once a rule needs it, so a
/// filter of plain endings never reads the database.
type Types = fn() -> &'static MimeDatabase;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FilterRule {
    Glob(String),
    /// A media type, optionally with a wildcard subtype such as `image/*`.
    MimeType(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Filter {
    pub label: String,
    rules: Vec<FilterRule>,
    /// Kept separate from rules because extensions match ASCII case-insensitively while portal
    /// globs are case-sensitive.
    extensions: Vec<String>,
    /// The endings the globs stand for, lower-cased, for saving only.
    endings: Vec<String>,
}

impl Default for Filter {
    fn default() -> Self {
        Self::everything()
    }
}

impl Filter {
    #[must_use]
    pub fn everything() -> Self {
        Self {
            label: "All files".to_owned(),
            rules: Vec::new(),
            extensions: Vec::new(),
            endings: Vec::new(),
        }
    }

    /// A filter made from already validated portal rules.
    #[must_use]
    pub fn from_rules(label: impl Into<String>, rules: Vec<FilterRule>) -> Self {
        Self {
            label: label.into(),
            endings: rules
                .iter()
                .filter_map(|rule| match rule {
                    FilterRule::Glob(pattern) => file_glob::ending(pattern),
                    FilterRule::MimeType(_) => None,
                })
                .collect(),
            rules,
            extensions: Vec::new(),
        }
    }

    /// The extension-shaped form repository apps have historically used.
    #[must_use]
    pub fn named_extensions<I, S>(label: impl Into<String>, extensions: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let extensions = extensions
            .into_iter()
            .map(|extension| extension.as_ref().trim_start_matches('.').to_lowercase())
            .filter(|extension| !extension.is_empty())
            .collect::<Vec<_>>();
        Self {
            label: label.into(),
            rules: Vec::new(),
            extensions,
            endings: Vec::new(),
        }
    }

    #[must_use]
    pub fn rules(&self) -> &[FilterRule] {
        &self.rules
    }

    #[must_use]
    pub fn offers_everything(&self) -> bool {
        self.rules.is_empty() && self.extensions.is_empty()
    }

    /// Whether `name` satisfies any rule. Directories are intentionally not
    /// represented here: every chooser always offers those for navigation.
    #[must_use]
    pub fn offers_name(&self, name: &[u8]) -> bool {
        self.offers_name_by(MimeDatabase::shared, name)
    }

    fn offers_name_by(&self, types: Types, name: &[u8]) -> bool {
        self.offers_everything()
            || self
                .extensions
                .iter()
                .any(|extension| extension_at(name, extension).is_some())
            || self.rules.iter().any(|rule| match rule {
                FilterRule::Glob(pattern) => {
                    file_glob::matches(&file_glob::tokens(pattern.as_bytes()), name)
                }
                FilterRule::MimeType(_) => false,
            })
            || (self.media_types().next().is_some() && types().is_any(name, self.media_types()))
    }

    fn media_types(&self) -> impl Iterator<Item = &str> {
        self.rules.iter().filter_map(|rule| match rule {
            FilterRule::MimeType(pattern) => Some(pattern.as_str()),
            FilterRule::Glob(_) => None,
        })
    }

    /// The ending a name saved under this filter gets: the first one it
    /// states itself, or else the usual one of the first single media type it
    /// names. A wildcard says nothing about how a file should be called.
    #[must_use]
    pub fn default_extension(&self) -> Option<&str> {
        self.default_extension_by(MimeDatabase::shared)
    }

    fn default_extension_by(&self, types: Types) -> Option<&str> {
        self.extensions
            .first()
            .or_else(|| self.endings.first())
            .map(String::as_str)
            .or_else(|| {
                self.media_types()
                    .filter(|kind| !kind.ends_with("/*"))
                    .find_map(|kind| types().extension_for(kind))
            })
    }

    /// `name` without the ending that makes it one of this filter's, however
    /// many dots that has.
    #[must_use]
    pub fn without_its_ending<'a>(&self, name: &'a str) -> &'a str {
        self.without_its_ending_by(MimeDatabase::shared, name)
    }

    fn without_its_ending_by<'a>(&self, types: Types, name: &'a str) -> &'a str {
        self.extensions
            .iter()
            .chain(&self.endings)
            .filter_map(|extension| extension_at(name.as_bytes(), extension))
            .chain(self.media_types().filter_map(|kind| {
                types()
                    .ending_of(name, kind)
                    .map(|length| name.len() - length)
            }))
            .min()
            .map_or(name, |dot| &name[..dot])
    }

    /// Adds the filter's default ending when the typed name matches no rule.
    /// This is a suggestion, not validation: a person may still type a name
    /// covered by a more expressive glob or media type.
    #[must_use]
    pub fn ended_the_right_way(&self, name: &str) -> String {
        self.ended_the_right_way_by(MimeDatabase::shared, name)
    }

    fn ended_the_right_way_by(&self, types: Types, name: &str) -> String {
        if name.is_empty() || self.offers_name_by(types, name.as_bytes()) {
            return name.to_owned();
        }
        let Some(extension) = self.default_extension_by(types) else {
            return name.to_owned();
        };
        let stem = name.trim_end_matches('.');
        // `backup.tar` is already half way to `backup.tar.gz`.
        let begun = extension
            .match_indices('.')
            .filter_map(|(at, _)| extension_at(stem.as_bytes(), &extension[..at]))
            .min()
            .filter(|dot| *dot > 0);
        format!("{}.{extension}", &stem[..begun.unwrap_or(stem.len())])
    }

    /// What `name` becomes when a person who had chosen `previous` chooses
    /// this filter. The old ending gives way to the new one; a name this
    /// filter offers already, or has no ending for, stays as it is.
    #[must_use]
    pub fn renamed_from(&self, previous: &Self, name: &str) -> String {
        self.renamed_from_by(MimeDatabase::shared, previous, name)
    }

    fn renamed_from_by(&self, types: Types, previous: &Self, name: &str) -> String {
        if self.offers_name_by(types, name.as_bytes()) || self.default_extension_by(types).is_none()
        {
            return name.to_owned();
        }
        match previous.without_its_ending_by(types, name) {
            "" => name.to_owned(),
            stem => self.ended_the_right_way_by(types, stem),
        }
    }
}

/// Where the dot of `extension` stands in `name`, when the name ends with it
/// in any case. `extension` is lower-case and may have dots of its own.
fn extension_at(name: &[u8], extension: &str) -> Option<usize> {
    name.iter()
        .enumerate()
        .filter(|(_, byte)| **byte == b'.')
        .map(|(dot, _)| dot)
        .find(|dot| {
            let ending = &name[dot + 1..];
            if extension.is_ascii() {
                return ending.eq_ignore_ascii_case(extension.as_bytes());
            }
            std::str::from_utf8(ending).is_ok_and(|ending| ending.to_lowercase() == extension)
        })
}

/// Whether a portal MIME filter uses the registered media-type token grammar
/// and, at most, the standard whole-subtype wildcard (`image/*`).
#[must_use]
pub fn valid_mime_type_pattern(pattern: &str) -> bool {
    let Some((kind, subtype)) = pattern.split_once('/') else {
        return false;
    };
    if subtype.contains('/') || !valid_mime_token(kind) {
        return false;
    }
    subtype == "*" || valid_mime_token(subtype)
}

fn valid_mime_token(token: &str) -> bool {
    let mut bytes = token.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_alphanumeric())
        && token.len() <= 127
        && bytes.all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(
                    byte,
                    b'!' | b'#' | b'$' | b'&' | b'^' | b'_' | b'.' | b'+' | b'-'
                )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portal_globs_and_media_types_select_names() {
        let pictures = Filter::from_rules(
            "Pictures",
            vec![
                FilterRule::Glob("holiday-??.[pP][nN][gG]".to_owned()),
                FilterRule::MimeType("image/jpeg".to_owned()),
            ],
        );
        assert!(pictures.offers_name(b"holiday-24.PNG"));
        assert!(pictures.offers_name(b"portrait.jpg"));
        assert!(!pictures.offers_name(b"notes.txt"));
    }

    #[test]
    fn wildcard_media_types_cover_their_kind_only() {
        let audio = Filter::from_rules("Audio", vec![FilterRule::MimeType("audio/*".to_owned())]);
        assert!(audio.offers_name(b"song.mp3"));
        assert!(!audio.offers_name(b"clip.mp4"));
    }

    #[test]
    fn portal_mime_patterns_accept_registered_tokens_and_only_subtype_wildcards() {
        assert!(valid_mime_type_pattern("image/*"));
        assert!(valid_mime_type_pattern("application/vnd.example_item+json"));
        assert!(!valid_mime_type_pattern("*/png"));
        assert!(!valid_mime_type_pattern("image/p*"));
        assert!(!valid_mime_type_pattern("image/png; charset=utf-8"));
    }

    #[test]
    fn a_simple_filter_supplies_and_replaces_its_extension() {
        let pictures = Filter::named_extensions("Pictures", ["png", ".jpg"]);
        assert_eq!(pictures.default_extension(), Some("png"));
        assert!(pictures.offers_name(b"HOLIDAY.PNG"));
        assert_eq!(pictures.ended_the_right_way("holiday"), "holiday.png");
        assert_eq!(pictures.ended_the_right_way("holiday.jpg"), "holiday.jpg");
        assert_eq!(pictures.without_its_ending("holiday.PNG"), "holiday");

        let drawings = Filter::named_extensions("Drawings", ["ÄBC"]);
        assert!(drawings.offers_name("plan.äbc".as_bytes()));
        assert_eq!(drawings.without_its_ending("plan.ÄBC"), "plan");
    }

    /// Filters against the types known without any installed database, so
    /// that nothing here depends on the machine testing it.
    fn types() -> &'static MimeDatabase {
        static TYPES: std::sync::OnceLock<MimeDatabase> = std::sync::OnceLock::new();
        TYPES.get_or_init(|| MimeDatabase::read(&[]))
    }

    fn globs(patterns: &[&str]) -> Filter {
        let rule = |pattern: &&str| FilterRule::Glob((*pattern).to_owned());
        Filter::from_rules("Globs", patterns.iter().map(rule).collect())
    }

    fn media(patterns: &[&str]) -> Filter {
        let rule = |pattern: &&str| FilterRule::MimeType((*pattern).to_owned());
        Filter::from_rules("Types", patterns.iter().map(rule).collect())
    }

    #[test]
    fn media_types_offer_every_file_of_their_kind() {
        for (patterns, offered, left_out) in [
            (
                &["audio/*"][..],
                &["a.flac", "a.opus", "a.MP3"][..],
                &["a.mkv", "a"][..],
            ),
            (&["image/*"], &["a.avif", "a.heic", "a.svg"], &["a.pdf"]),
            (&["video/*"], &["a.mkv", "a.mov"], &["a.flac"]),
            (
                &["text/plain"],
                &["a.py", "a.json", "a.md", "a.txt"],
                &["a.png"],
            ),
            (
                &["image/png", "audio/x-wav"],
                &["a.png", "a.wav"],
                &["a.jpg"],
            ),
            (
                &["application/x-zstd-compressed-tar"],
                &["a.tar.zst"],
                &["a.zst"],
            ),
        ] {
            let filter = media(patterns);
            for name in offered {
                assert!(
                    filter.offers_name_by(types, name.as_bytes()),
                    "{patterns:?} {name}"
                );
            }
            for name in left_out {
                assert!(
                    !filter.offers_name_by(types, name.as_bytes()),
                    "{patterns:?} {name}"
                );
            }
        }
    }

    #[test]
    fn endings_of_several_parts_come_and_go_whole() {
        let gz = globs(&["*.tar.gz", "*.tgz"]);
        let zst = globs(&["*.tar.zst"]);
        assert_eq!(gz.default_extension(), Some("tar.gz"));
        assert_eq!(gz.without_its_ending("backup.tar.gz"), "backup");
        assert_eq!(gz.without_its_ending("backup.TGZ"), "backup");
        assert_eq!(gz.without_its_ending("backup.gz"), "backup.gz");
        assert_eq!(gz.ended_the_right_way("backup"), "backup.tar.gz");
        assert_eq!(gz.ended_the_right_way("backup."), "backup.tar.gz");
        assert_eq!(gz.ended_the_right_way("backup.tar"), "backup.tar.gz");
        assert_eq!(gz.ended_the_right_way("v1.2"), "v1.2.tar.gz");
        assert_eq!(gz.ended_the_right_way("backup.tgz"), "backup.tgz");
        assert_eq!(zst.renamed_from(&gz, "backup.tar.gz"), "backup.tar.zst");
        assert_eq!(gz.renamed_from(&zst, "backup.tar.zst"), "backup.tar.gz");
        let named = Filter::named_extensions("Archives", [".tar.gz"]);
        assert!(named.offers_name(b"BACKUP.TAR.GZ"));
        assert!(!named.offers_name(b"backup.gz"));
        assert_eq!(named.without_its_ending("backup.tar.gz"), "backup");
    }

    #[test]
    fn a_toolkits_either_case_glob_names_its_ending() {
        let png = globs(&["*.[pP][nN][gG]"]);
        let jpeg = globs(&["*.[jJ][pP][gG]"]);
        assert_eq!(png.default_extension(), Some("png"));
        assert_eq!(png.ended_the_right_way("holiday"), "holiday.png");
        assert_eq!(jpeg.renamed_from(&png, "holiday.PNG"), "holiday.jpg");
    }

    #[test]
    fn media_types_swap_endings_when_saving() {
        let renamed =
            |to: &Filter, from: &Filter, name: &str| to.renamed_from_by(types, from, name);
        let [png, jpeg, flac, pdf] = [
            media(&["image/png"]),
            media(&["image/jpeg"]),
            media(&["audio/flac"]),
            media(&["application/pdf"]),
        ];
        assert_eq!(png.ended_the_right_way_by(types, "holiday"), "holiday.png");
        assert_eq!(flac.ended_the_right_way_by(types, "song"), "song.flac");
        assert_eq!(renamed(&jpeg, &png, "holiday.png"), "holiday.jpg");
        assert_eq!(renamed(&png, &jpeg, "holiday.JPEG"), "holiday.png");
        assert_eq!(renamed(&pdf, &png, "v1.2.png"), "v1.2.pdf");
        assert_eq!(renamed(&globs(&["*.webp"]), &png, "a.png"), "a.webp");
        let packed = media(&["application/x-zstd-compressed-tar"]);
        let older = media(&["application/x-compressed-tar"]);
        assert_eq!(renamed(&packed, &older, "a.tar.gz"), "a.tar.zst");
        // A glob says how the caller wants its files called.
        let both = Filter::from_rules(
            "JPEG",
            vec![
                FilterRule::MimeType("image/jpeg".to_owned()),
                FilterRule::Glob("*.jpe".to_owned()),
            ],
        );
        assert_eq!(both.default_extension_by(types), Some("jpe"));
    }

    #[test]
    fn a_name_keeps_an_ending_the_new_filter_takes_or_cannot_replace() {
        let png = media(&["image/png"]);
        for next in [
            Filter::everything(),
            media(&["image/*"]),
            globs(&["*.jpg", "*.png"]),
            media(&["video/*"]),
        ] {
            assert_eq!(
                next.renamed_from_by(types, &png, "holiday.png"),
                "holiday.png",
                "{next:?}"
            );
        }
        assert_eq!(
            media(&["image/jpeg"]).renamed_from_by(types, &png, ".png"),
            ".png",
            "an ending alone is all the name there is"
        );
    }
}
