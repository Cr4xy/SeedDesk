//! Static catalog-only search (page and tab titles, summaries, setting names and their synonyms) so
//! results appear before opening pages and never wake backends; uses seeddesk_app_ui::search
//! unordered/accent-insensitive word matching.

use std::cmp::Reverse;

use seeddesk_app_ui::search::{fold, Query, Rank};

use crate::page::{Entry, PageId, Tab, CATALOG};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    Page(PageId),
    Setting(PageId, &'static str),
}

impl Hit {
    pub const fn page(&self) -> PageId {
        match self {
            Hit::Page(page) | Hit::Setting(page, _) => *page,
        }
    }
}

/// The most settings shown under one page, so that a one-letter search does
/// not bury every page but the first under its own list.
pub const SETTINGS_PER_PAGE: usize = 4;

/// Which of a page's names answered, the most telling first: what a page or tab is called says
/// more about what it is for than any one setting on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Field {
    Title,
    Tab,
    /// A setting's own name, or another word for it.
    Name,
    /// Only the sentence under the title.
    Summary,
}

/// How well something answers, best greatest. A word begun outranks one only held inside another;
/// then the language the window is in outranks the catalog's English, which a person reading
/// another language may still type.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Score {
    begins_words: bool,
    in_own_language: bool,
    field: Reverse<Field>,
    rank: Rank,
}

struct Search {
    whole: Query,
    words: Vec<Query>,
}

impl Search {
    fn new(typed: &str) -> Self {
        let whole = Query::new(typed);
        let words = whole.words().iter().map(|word| Query::new(word)).collect();
        Self { whole, words }
    }

    /// How a catalog name answers `query`, in the window's language or in English. Another
    /// language's window takes English only where it begins a word: "Ton" is no "Pen buttons".
    fn name(query: &Query, name: &'static str, field: Field) -> Option<Score> {
        let shown = crate::localization::text(name);
        let score = |rank: Rank, in_own_language| Score {
            begins_words: rank.begins_words(),
            in_own_language,
            field: Reverse(field),
            rank,
        };
        let own = query.rank(shown).map(|rank| score(rank, true));
        let english = (shown != name)
            .then(|| query.rank(name))
            .flatten()
            .filter(Rank::begins_words)
            .map(|rank| score(rank, false));
        own.max(english)
    }

    /// How `name` answers everything typed, with the words it does not hold found in `around`, the
    /// titles it stands under: "sound mute" is the Sound page's Mute. A name holding none of the
    /// words is no answer, however well its page is.
    fn narrowed(&self, name: &'static str, field: Field, around: &[&'static str]) -> Option<Score> {
        if let Some(score) = Self::name(&self.whole, name, field) {
            return Some(score);
        }
        let mut own: Option<Score> = None;
        let mut begins_words = true;
        let mut in_own_language = true;
        for word in &self.words {
            let held = Self::name(word, name, field);
            own = own.max(held);
            let found = around
                .iter()
                .filter_map(|title| Self::name(word, title, field))
                .chain(held)
                .max()?;
            begins_words &= found.begins_words;
            in_own_language &= found.in_own_language;
        }
        Some(Score {
            begins_words,
            in_own_language,
            ..own?
        })
    }

    /// The settings of one page that answer, best first, each once however many names say it.
    fn settings(&self, entry: &Entry) -> Vec<(Score, &'static str)> {
        let mut found = Vec::new();
        let mut take = |names: &'static [&'static str], around: &[&'static str]| {
            found.extend(names.iter().filter_map(|setting| {
                Some((self.narrowed(setting, Field::Name, around)?, *setting))
            }));
        };
        take(entry.settings, &[entry.title]);
        for tab in entry.tabs {
            take(tab.settings, &[entry.title, tab.title]);
        }
        // A tab is listed like a setting, so that choosing it opens the page on that tab.
        found.extend(
            entry
                .tabs
                .iter()
                .filter_map(|tab| Some((self.tab(entry, tab)?, tab.title))),
        );
        found.sort_by_key(|(score, _)| Reverse(*score));
        let mut shown = std::collections::BTreeSet::new();
        found.retain(|(_, setting)| shown.insert(fold(crate::localization::text(setting))));
        found
    }

    fn tab(&self, entry: &Entry, tab: &Tab) -> Option<Score> {
        self.narrowed(tab.title, Field::Tab, &[entry.title])
            .max(self.synonym(tab.synonyms, &[entry.title, tab.title]))
    }

    fn synonym(&self, synonyms: &'static [&'static str], around: &[&'static str]) -> Option<Score> {
        synonyms
            .iter()
            .filter_map(|synonym| self.narrowed(synonym, Field::Name, around))
            .max()
    }

    /// How the page answers by what it is called and what is said about it.
    fn page(&self, entry: &Entry) -> Option<Score> {
        [
            Self::name(&self.whole, entry.title, Field::Title),
            self.synonym(entry.synonyms, &[entry.title]),
            self.narrowed(entry.summary, Field::Summary, &[entry.title]),
        ]
        .into_iter()
        .flatten()
        .max()
    }
}

/// Returns ranked matching pages, each followed by its top matching settings and tabs.
pub fn hits(typed: &str) -> Vec<Hit> {
    let search = Search::new(typed);
    if search.whole.is_empty() {
        return Vec::new();
    }
    let mut pages: Vec<(Score, Vec<Hit>)> = CATALOG
        .iter()
        .filter_map(|entry| {
            let settings = search.settings(entry);
            let best = search
                .page(entry)
                .max(settings.first().map(|(score, _)| *score))?;
            let mut lines = vec![Hit::Page(entry.id)];
            lines.extend(
                settings
                    .into_iter()
                    .take(SETTINGS_PER_PAGE)
                    .map(|(_, setting)| Hit::Setting(entry.id, setting)),
            );
            Some((best, lines))
        })
        .collect();
    pages.sort_by_key(|(score, _)| Reverse(*score));
    pages.into_iter().flat_map(|(_, lines)| lines).collect()
}

#[cfg(test)]
mod tests {
    use super::{hits, Hit, SETTINGS_PER_PAGE};
    use crate::page::PageId;
    use seeddesk_app_services::regional;
    use seeddesk_settings_ui::test_support::german_us as german;

    fn pages(typed: &str) -> Vec<PageId> {
        hits(typed)
            .iter()
            .filter_map(|hit| match hit {
                Hit::Page(page) => Some(*page),
                Hit::Setting(..) => None,
            })
            .collect()
    }

    fn settings_of(typed: &str, page: PageId) -> Vec<&'static str> {
        hits(typed)
            .into_iter()
            .filter_map(|hit| match hit {
                Hit::Setting(of, setting) if of == page => Some(setting),
                _ => None,
            })
            .collect()
    }

    /// `first` are found, in any order, before `later`, which a search may not find at all.
    #[track_caller]
    fn ahead(typed: &str, first: &[PageId], later: PageId) {
        let found = pages(typed);
        let place = |page: &PageId| found.iter().position(|found| found == page);
        for page in first {
            let at = place(page).unwrap_or_else(|| panic!("{typed} misses {page:?}: {found:?}"));
            assert!(
                place(&later).is_none_or(|later| at < later),
                "{typed}: {found:?}"
            );
        }
    }

    #[test]
    fn what_a_page_or_tab_is_called_outranks_a_setting_of_that_name_elsewhere() {
        use PageId::{
            Accessibility, Account, Appearance, AssetRepositories, Bluetooth, Clipboard, Fun,
            Keyboard, Keyrings, Mouse,
        };
        for (typed, page) in [
            ("mouse", Mouse),
            ("theme", Appearance),
            ("themes", Appearance),
            ("typing", Keyboard),
            ("app shortcuts", Keyboard),
            ("connections", PageId::Network),
            ("network activity", PageId::Network),
            ("bluetooth", Bluetooth),
        ] {
            assert_eq!(pages(typed)[0], page, "{typed}: {:?}", pages(typed));
        }
        ahead("theme", &[Appearance], AssetRepositories);
        ahead("typing", &[Keyboard], Accessibility);
        ahead("pointer", &[Mouse, Accessibility], Fun);
        ahead("passwords", &[Keyrings, Account], Clipboard);
        regional::with_preferences(&german(), || {
            for (typed, page) in [
                ("maus", Mouse),
                ("thema", Appearance),
                ("design", Appearance),
                ("designs", Appearance),
                ("texteingabe", Keyboard),
                ("mouse", Mouse),
                ("ton", PageId::Sound),
            ] {
                assert_eq!(pages(typed)[0], page, "{typed}: {:?}", pages(typed));
            }
            ahead("zeiger", &[Mouse, Accessibility], Fun);
            ahead("passwort", &[Keyrings, Account], Clipboard);
        });
    }

    #[test]
    fn a_pages_name_lists_only_the_settings_that_answer_too() {
        assert_eq!(hits("bluetooth")[..1], [Hit::Page(PageId::Bluetooth)]);
        assert_eq!(
            settings_of("bluetooth", PageId::Bluetooth),
            ["Turn Bluetooth on or off"]
        );
        assert!(settings_of("appearance", PageId::Appearance).is_empty());
    }

    #[test]
    fn a_tab_is_listed_by_its_title_and_by_the_other_words_for_it() {
        for (typed, page, tab) in [
            ("typing", PageId::Keyboard, "Typing"),
            ("App shortcuts", PageId::Keyboard, "App shortcuts"),
            ("fcitx5", PageId::Keyboard, "Keyboard layouts"),
            ("connections", PageId::Network, "Connections"),
            ("network ipv6", PageId::Network, "Connections"),
            ("dark", PageId::Appearance, "Themes"),
        ] {
            assert_eq!(settings_of(typed, page).first(), Some(&tab), "{typed}");
        }
    }

    #[test]
    fn a_synonym_finds_its_page_and_is_never_shown() {
        for (typed, page) in [
            ("sproutling", PageId::Fun),
            ("world clock", PageId::Time),
            ("flatpak", PageId::OwnFiles),
            ("obex", PageId::Bluetooth),
            ("mime", PageId::DefaultApplications),
        ] {
            assert_eq!(hits(typed), [Hit::Page(page)], "{typed}");
        }
        for page in &crate::page::CATALOG {
            for synonym in page.every_synonym() {
                let found = hits(synonym);
                assert!(found.contains(&Hit::Page(page.id)), "{synonym}: {found:?}");
                assert!(
                    page.every_setting().all(|setting| setting != synonym),
                    "{synonym} is already a setting of {}",
                    page.title
                );
            }
        }
    }

    #[test]
    fn two_names_shown_alike_are_one_line() {
        regional::with_preferences(&german(), || {
            let shown: Vec<_> = settings_of("zeiger", PageId::Accessibility)
                .into_iter()
                .map(crate::localization::text)
                .collect();
            let once: std::collections::BTreeSet<_> = shown.iter().collect();
            assert!(shown.contains(&"Zeigergröße"), "{shown:?}");
            assert_eq!(once.len(), shown.len(), "{shown:?}");
        });
    }

    #[test]
    fn english_answers_a_german_window_only_where_it_begins_a_word() {
        regional::with_preferences(&german(), || {
            assert!(!pages("ton").contains(&PageId::Tablet), "Pen but-ton-s");
            assert!(hits("pen buttons").contains(&Hit::Setting(PageId::Tablet, "Pen buttons")));
            assert!(
                pages("bild").contains(&PageId::Appearance),
                "a German word is still found inside a longer one"
            );
        });
        assert!(
            pages("ton").contains(&PageId::Tablet),
            "a window in English takes a part of a word"
        );
    }

    #[test]
    fn nothing_typed_is_no_search() {
        assert!(hits("").is_empty());
        assert!(hits("   ").is_empty());
    }

    #[test]
    fn a_setting_is_found_by_its_own_name_in_any_case() {
        let found = hits("WALLPAPER");
        assert_eq!(found[0], Hit::Page(PageId::Appearance));
        assert!(found.contains(&Hit::Setting(PageId::Appearance, "Wallpaper")));
    }

    #[test]
    fn every_word_has_to_be_found_but_in_any_order() {
        let found = hits("passphrase wifi");
        assert!(found.contains(&Hit::Setting(PageId::Network, "Wi-Fi passphrase")));
        assert!(!found.iter().any(|hit| hit.page() == PageId::Keyrings));
    }

    #[test]
    fn what_super_escape_does_is_found_by_how_a_person_names_it() {
        for typed in [
            "super escape",
            "shutdown shortcut",
            "power off",
            "shutting down",
        ] {
            assert!(
                hits(typed).contains(&Hit::Page(PageId::Keyboard)),
                "{typed} did not find the Keyboard page"
            );
        }
    }

    #[test]
    fn a_page_title_finds_the_page() {
        let found = hits("bluetooth");
        assert!(found.contains(&Hit::Page(PageId::Bluetooth)));
    }

    #[test]
    fn a_word_of_the_page_title_narrows_its_settings() {
        let found = hits("sound mute");
        assert_eq!(
            found,
            vec![
                Hit::Page(PageId::Sound),
                Hit::Setting(PageId::Sound, "Mute")
            ]
        );
    }

    #[test]
    fn one_page_never_shows_more_than_a_handful_of_settings() {
        for page in PageId::ALL {
            let shown = hits("e")
                .into_iter()
                .filter(|hit| matches!(hit, Hit::Setting(of, _) if *of == page))
                .count();
            assert!(shown <= SETTINGS_PER_PAGE);
        }
    }

    #[test]
    fn the_page_that_answers_best_comes_first() {
        let found = hits("keyboard");
        assert_eq!(
            found[0],
            Hit::Page(PageId::Keyboard),
            "the page called what was typed leads, wherever the catalog keeps it"
        );
        let found = hits("WI-FI");
        assert_eq!(found[0], Hit::Page(PageId::Network));
        assert_eq!(found[1], Hit::Setting(PageId::Network, "Wi-Fi"));
        assert_eq!(
            hits("wifi")[..2],
            found[..2],
            "a hyphen is no part of what was typed"
        );
    }

    #[test]
    fn a_page_shows_the_settings_that_answer_best() {
        let shown = settings_of("background", PageId::Appearance);
        assert_eq!(
            shown[..2],
            ["Background", "Background picture"],
            "the tab called what was typed, then a name that begins with it, stand above those \
             that only hold it"
        );
    }

    #[test]
    fn a_setting_on_a_tab_is_found_on_the_page_the_tab_is_on() {
        let found = hits("dependency updates");
        assert_eq!(found[0], Hit::Page(PageId::Network));
        assert!(found.contains(&Hit::Setting(PageId::Network, "Dependency updates")));
        assert!(
            hits("network activity").contains(&Hit::Setting(PageId::Network, "Network activity"))
        );
    }

    #[test]
    fn a_search_that_matches_nothing_finds_nothing() {
        assert!(hits("xyzzy").is_empty());
    }
}
