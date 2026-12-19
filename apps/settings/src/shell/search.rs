//! Static catalog-only search (page titles, summaries, setting names) so results appear before
//! opening pages and never wake backends; uses seeddesk_app_ui::search unordered/accent-insensitive
//! word matching.

use std::cmp::Reverse;

use seeddesk_app_ui::search::{Query, Rank};

use crate::page::{PageId, CATALOG};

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

/// Returns ranked matching pages followed by their top matching settings; settings match against
/// both their name and page title so page words narrow setting matches.
pub fn hits(typed: &str) -> Vec<Hit> {
    let search = Query::new(typed);
    if search.is_empty() {
        return Vec::new();
    }
    let mut pages: Vec<(Rank, Vec<Hit>)> = Vec::new();
    for entry in &CATALOG {
        let page = search.rank_any([
            entry.display_title(),
            entry.display_summary(),
            entry.title,
            entry.summary,
        ]);
        let mut settings: Vec<(Rank, &'static str)> = entry
            .every_setting()
            .filter_map(|setting| {
                Some((
                    search.rank_any([
                        crate::localization::text(setting),
                        entry.display_title(),
                        setting,
                        entry.title,
                    ])?,
                    setting,
                ))
            })
            .collect();
        settings.sort_by_key(|(rank, _)| Reverse(*rank));
        settings.truncate(SETTINGS_PER_PAGE);
        let Some(best) = page
            .into_iter()
            .chain(settings.first().map(|(rank, _)| *rank))
            .max()
        else {
            continue;
        };
        let mut lines = vec![Hit::Page(entry.id)];
        lines.extend(
            settings
                .into_iter()
                .map(|(_, setting)| Hit::Setting(entry.id, setting)),
        );
        pages.push((best, lines));
    }
    pages.sort_by_key(|(rank, _)| Reverse(*rank));
    pages.into_iter().flat_map(|(_, lines)| lines).collect()
}

#[cfg(test)]
mod tests {
    use super::{hits, Hit, SETTINGS_PER_PAGE};
    use crate::page::PageId;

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
        let found = hits("background");
        let shown: Vec<_> = found
            .iter()
            .filter_map(|hit| match hit {
                Hit::Setting(PageId::Appearance, setting) => Some(*setting),
                _ => None,
            })
            .collect();
        assert_eq!(
            shown.first(),
            Some(&"Background picture"),
            "a name that begins with the word stands above one that only holds it"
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
