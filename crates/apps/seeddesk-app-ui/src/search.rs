//! Shared cross-window search matching: folds case, Latin accents, combining marks, and hyphens
//! ("wifi" matches "Wi-Fi"); requires all query words across any item text, and ranks
//! exact/prefix/word-start/substring matches by field priority with stable ties.

use std::cmp::Reverse;
use std::ops::Range;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Query {
    /// The whole of it, folded, each run of space or hyphens made one space.
    phrase: String,
    words: Vec<String>,
}

impl Query {
    #[must_use]
    pub fn new(typed: &str) -> Self {
        let folded = fold(typed);
        let words: Vec<String> = folded
            .split(|c: char| c.is_whitespace() || c == '-')
            .filter(|word| !word.is_empty())
            .map(str::to_owned)
            .collect();
        Self {
            phrase: words.join(" "),
            words,
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }

    #[must_use]
    pub fn words(&self) -> &[String] {
        &self.words
    }

    #[must_use]
    pub fn matches(&self, text: &str) -> bool {
        self.rank(text).is_some()
    }

    #[must_use]
    pub fn matches_any<'a>(&self, texts: impl IntoIterator<Item = &'a str>) -> bool {
        self.rank_any(texts).is_some()
    }

    #[must_use]
    pub fn rank(&self, text: &str) -> Option<Rank> {
        self.rank_any([text])
    }

    /// Ranks an item across texts (ordered most-important first); returns None if any query word is
    /// missing from all texts.
    #[must_use]
    pub fn rank_any<'a>(&self, texts: impl IntoIterator<Item = &'a str>) -> Option<Rank> {
        if self.is_empty() {
            return Some(Rank::EVERYTHING);
        }
        let texts: Vec<Spellings> = texts.into_iter().map(Spellings::new).collect();
        let mut every_word_starts = true;
        let mut first = usize::MAX;
        for word in &self.words {
            let mut best = None;
            for (index, text) in texts.iter().enumerate() {
                if let Some(place) = text.placement(word) {
                    best = best.max(Some(place));
                    first = first.min(index);
                }
            }
            every_word_starts &= best? > Placement::Inside;
        }
        // Evaluates whole-phrase placement and length against the highest-priority text that
        // matched any word.
        let text = &texts[first];
        Some(Rank {
            words: every_word_starts,
            text: Reverse(first),
            whole: text.placement(&self.phrase),
            length: Reverse(text.length),
        })
    }

    /// Every place in `text` one of the words stands, as bytes of `text` itself, in order and
    /// without overlaps: what a list lights up to show why an item is there.
    #[must_use]
    pub fn found_in(&self, text: &str) -> Vec<Range<usize>> {
        if self.is_empty() {
            return Vec::new();
        }
        let mut found = Vec::new();
        for apart in [true, false] {
            if !apart && !text.contains('-') {
                break;
            }
            // The folded text, and for each of its bytes the character it was made from.
            let mut folded = String::with_capacity(text.len());
            let mut from: Vec<Range<usize>> = Vec::with_capacity(text.len());
            for (at, character) in text.char_indices() {
                let mut buffer = [0; 4];
                match character {
                    '-' if apart => folded.push(' '),
                    '-' => {}
                    _ => folded.push_str(&fold(character.encode_utf8(&mut buffer))),
                }
                from.resize(folded.len(), at..at + character.len_utf8());
            }
            for word in &self.words {
                for (at, _) in folded.match_indices(word.as_str()) {
                    let end = from[at + word.len() - 1].end;
                    // A letter keeps the marks written over it.
                    let marks: usize = text[end..]
                        .chars()
                        .take_while(|c| is_combining_mark(*c))
                        .map(char::len_utf8)
                        .sum();
                    found.push(from[at].start..end + marks);
                }
            }
        }
        found.sort_by_key(|range| (range.start, range.end));
        let mut apart: Vec<Range<usize>> = Vec::with_capacity(found.len());
        for range in found {
            match apart.last_mut() {
                Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
                _ => apart.push(range),
            }
        }
        apart
    }

    /// Filters and stably sorts items best-first; texts must yield each item's strings
    /// most-important-first.
    #[must_use]
    pub fn sorted<'a, T, I>(&self, items: &'a [T], mut texts: impl FnMut(&'a T) -> I) -> Vec<&'a T>
    where
        I: IntoIterator<Item = &'a str>,
    {
        let mut answers: Vec<(Rank, &T)> = items
            .iter()
            .filter_map(|item| Some((self.rank_any(texts(item))?, item)))
            .collect();
        answers.sort_by_key(|entry| std::cmp::Reverse(entry.0));
        answers.into_iter().map(|(_, item)| item).collect()
    }
}

/// Derived Ord defines ranking priority (greater is better): all words at word-starts >
/// highest-priority matching text (Reverse) > whole-phrase placement in that text > shorter text
/// length (Reverse).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Rank {
    words: bool,
    text: Reverse<usize>,
    whole: Option<Placement>,
    length: Reverse<usize>,
}

impl Rank {
    /// What every item ranks when nothing was typed: all alike, so a list
    /// keeps its own order.
    const EVERYTHING: Self = Self {
        words: true,
        text: Reverse(0),
        whole: Some(Placement::Exact),
        length: Reverse(0),
    };

    /// Whether every word typed begins a word of what was searched, rather than standing somewhere
    /// inside one.
    #[must_use]
    pub const fn begins_words(&self) -> bool {
        self.words
    }
}

/// Where in a text a word was found, worst first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Placement {
    Inside,
    WordStart,
    Start,
    Exact,
}

/// One text an item is searched by, folded, in the two ways a hyphen in it
/// can be read: as the break between two words, so "fi" begins a word of
/// "Wi-Fi", and as nothing at all, so "wifi" is the whole of it.
struct Spellings {
    apart: String,
    joined: Option<String>,
    /// How many characters it has, hyphens read as breaks.
    length: usize,
}

impl Spellings {
    fn new(text: &str) -> Self {
        let folded = fold(text);
        let joined = folded.contains('-').then(|| folded.replace('-', ""));
        let apart = folded.replace('-', " ");
        Self {
            length: apart.chars().count(),
            apart,
            joined,
        }
    }

    fn placement(&self, word: &str) -> Option<Placement> {
        let joined = self
            .joined
            .as_deref()
            .and_then(|joined| placement(joined, word));
        placement(&self.apart, word).max(joined)
    }
}

/// Where `word` stands best in `text`, both folded.
fn placement(text: &str, word: &str) -> Option<Placement> {
    if text == word {
        return Some(Placement::Exact);
    }
    if text.starts_with(word) {
        return Some(Placement::Start);
    }
    let mut best = None;
    for (at, _) in text.match_indices(word) {
        let before = text[..at].chars().next_back();
        if before.is_none_or(|c| !c.is_alphanumeric()) {
            return Some(Placement::WordStart);
        }
        best = Some(Placement::Inside);
    }
    best
}

/// `text` as a search compares it: in lower case, every accented Latin letter
/// written as the letter it is an accented form of, and every combining mark
/// left out.
#[must_use]
pub fn fold(text: &str) -> String {
    let mut folded = String::with_capacity(text.len());
    for c in text.chars().flat_map(char::to_lowercase) {
        if is_combining_mark(c) {
            continue;
        }
        match unaccented(c) {
            Some(plain) => folded.push_str(plain),
            None => folded.push(c),
        }
    }
    folded
}

fn is_combining_mark(c: char) -> bool {
    matches!(c, '\u{0300}'..='\u{036f}' | '\u{1ab0}'..='\u{1aff}' | '\u{1dc0}'..='\u{1dff}' | '\u{20d0}'..='\u{20ff}' | '\u{fe20}'..='\u{fe2f}')
}

/// The plain letters a lower-case accented Latin letter is a form of: what a
/// search reads it as, and what a list of names files it under.
pub fn unaccented(c: char) -> Option<&'static str> {
    Some(match c {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' | 'ǎ' | 'ǻ' | 'ȁ' | 'ȃ' | 'ạ' | 'ả'
        | 'ấ' | 'ầ' | 'ẩ' | 'ẫ' | 'ậ' | 'ắ' | 'ằ' | 'ẳ' | 'ẵ' | 'ặ' => "a",
        'æ' | 'ǽ' => "ae",
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => "c",
        'ď' | 'đ' | 'ð' => "d",
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' | 'ȅ' | 'ȇ' | 'ẹ' | 'ẻ' | 'ẽ' | 'ế'
        | 'ề' | 'ể' | 'ễ' | 'ệ' => "e",
        'ĝ' | 'ğ' | 'ġ' | 'ģ' | 'ǧ' => "g",
        'ĥ' | 'ħ' => "h",
        'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' | 'ǐ' | 'ȉ' | 'ȋ' | 'ỉ' | 'ị' => {
            "i"
        }
        'ĳ' => "ij",
        'ĵ' => "j",
        'ķ' | 'ǩ' => "k",
        'ĺ' | 'ļ' | 'ľ' | 'ŀ' | 'ł' => "l",
        'ñ' | 'ń' | 'ņ' | 'ň' | 'ŉ' | 'ǹ' => "n",
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ŏ' | 'ő' | 'ơ' | 'ǒ' | 'ǿ' | 'ȍ' | 'ȏ' | 'ọ'
        | 'ỏ' | 'ố' | 'ồ' | 'ổ' | 'ỗ' | 'ộ' | 'ớ' | 'ờ' | 'ở' | 'ỡ' | 'ợ' => {
            "o"
        }
        'œ' => "oe",
        'ŕ' | 'ŗ' | 'ř' | 'ȑ' | 'ȓ' => "r",
        'ś' | 'ŝ' | 'ş' | 'š' | 'ș' => "s",
        'ß' => "ss",
        'ţ' | 'ť' | 'ŧ' | 'ț' => "t",
        'þ' => "th",
        'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' | 'ư' | 'ǔ' | 'ǖ' | 'ǘ' | 'ǚ'
        | 'ǜ' | 'ȕ' | 'ȗ' | 'ụ' | 'ủ' | 'ứ' | 'ừ' | 'ử' | 'ữ' | 'ự' => "u",
        'ŵ' => "w",
        'ý' | 'ÿ' | 'ŷ' | 'ỳ' | 'ỵ' | 'ỷ' | 'ỹ' => "y",
        'ź' | 'ż' | 'ž' => "z",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_was_found_is_told_in_bytes_of_the_text_itself() {
        let found = |typed: &str, text: &str| -> Vec<String> {
            Query::new(typed)
                .found_in(text)
                .into_iter()
                .map(|range| text[range].to_owned())
                .collect()
        };
        assert_eq!(found("cafe", "Das Café.txt"), ["Café"]);
        assert_eq!(found("cafe", "cafe\u{301} au lait"), ["cafe\u{301}"]);
        assert_eq!(found("strasse", "Hauptstraße 5"), ["straße"]);
        assert_eq!(found("s", "Straße"), ["S", "ß"]);
        assert_eq!(found("wifi", "Wi-Fi.conf"), ["Wi-Fi"]);
        assert_eq!(found("wi-fi", "Wi-Fi.conf"), ["Wi", "Fi"]);
        assert_eq!(
            found("report 2026", "2026 Report 2026"),
            ["2026", "Report", "2026"]
        );
        assert_eq!(found("aba", "ababa"), ["aba"], "no overlap is told twice");
        assert_eq!(found("ana nab", "ananab"), ["ananab"]);
        assert!(found("", "anything").is_empty());
        assert!(found("zebra", "anything").is_empty());
    }

    #[test]
    fn case_and_accents_do_not_matter() {
        assert_eq!(fold("Café au LAIT"), "cafe au lait");
        assert_eq!(fold("Straße"), "strasse");
        assert_eq!(fold("Ærø Œuvre"), "aero oeuvre");
        assert_eq!(
            fold("Cafe\u{301}"),
            "cafe",
            "a letter with its accent written as a separate mark is the same letter"
        );
        assert!(Query::new("cafe").matches("Le Café"));
        assert!(Query::new("CAFÉ").matches("le cafe"));
        assert!(Query::new("strasse").matches("Hauptstraße 4"));
        assert!(Query::new("Dvořák").matches("dvorak"));
    }

    #[test]
    fn nothing_typed_finds_everything_and_keeps_the_order() {
        let query = Query::new("  \t ");
        assert!(query.is_empty());
        assert!(query.matches(""));
        assert!(query.matches("anything"));
        let items = ["b", "a", "c"];
        assert_eq!(query.sorted(&items, |item| [*item]), [&"b", &"a", &"c"]);
    }

    #[test]
    fn every_word_has_to_be_found_in_any_order() {
        let query = Query::new("card  sound");
        assert_eq!(query.words(), ["card", "sound"]);
        assert!(query.matches("Sound card"));
        assert!(
            query.matches("The soundcard"),
            "a word may stand inside another"
        );
        assert!(!query.matches("Sound"), "one word missing is no match");
        assert!(!Query::new("card mouse").matches("Sound card"));
    }

    #[test]
    fn each_word_may_be_found_in_a_different_text() {
        let query = Query::new("audio intel");
        assert!(query.matches_any(["Built-in Audio", "Intel Corporation"]));
        assert!(!query.matches_any(["Built-in Audio", "Realtek"]));
        assert!(!query.matches_any(std::iter::empty::<&str>()));
    }

    #[test]
    fn exact_beats_start_beats_word_start_beats_inside() {
        let query = Query::new("fire");
        let exact = query.rank("Fire").unwrap();
        let start = query.rank("Firefox").unwrap();
        let word = query.rank("Camp fire songs").unwrap();
        let inside = query.rank("Bonfire").unwrap();
        assert!(exact > start, "{exact:?} outranks {start:?}");
        assert!(start > word, "{start:?} outranks {word:?}");
        assert!(word > inside, "{word:?} outranks {inside:?}");
        assert!(query.rank("Bonfire night").unwrap() < query.rank("Night fire").unwrap());
        assert_eq!(query.rank("Smoke"), None);
        assert!(exact.begins_words() && start.begins_words() && word.begins_words());
        assert!(!inside.begins_words());
    }

    #[test]
    fn the_whole_phrase_together_beats_its_words_apart() {
        let query = Query::new("sound card");
        let together = query.rank("Sound card settings").unwrap();
        let apart = query.rank("Card for the sound").unwrap();
        assert!(together > apart, "{together:?} outranks {apart:?}");
    }

    #[test]
    fn a_shorter_text_is_the_closer_answer() {
        let query = Query::new("wi");
        assert!(query.rank("Wired").unwrap() > query.rank("Wireless networks").unwrap());
    }

    #[test]
    fn a_more_important_text_outranks_a_better_placement_in_a_lesser_one() {
        let query = Query::new("star");
        let title = query.rank_any(["Lone Star", "Ana Starr"]).unwrap();
        let actor = query.rank_any(["The Long Night", "Star Hollis"]).unwrap();
        assert!(title > actor, "{title:?} outranks {actor:?}");
        assert!(
            actor > query.rank_any(["Mustard", "Ana"]).unwrap(),
            "a word found only inside another never beats one at a word's start"
        );
    }

    #[test]
    fn answers_are_sorted_best_first_and_alike_ones_keep_their_order() {
        let items = [
            "Bonfire",
            "Firewall b",
            "Fire",
            "Smoke",
            "Firewall a",
            "Camp fire",
        ];
        let query = Query::new("FIRE");
        assert_eq!(
            query.sorted(&items, |item| [*item]),
            [
                &"Fire",
                &"Firewall b",
                &"Firewall a",
                &"Camp fire",
                &"Bonfire"
            ]
        );
    }

    #[test]
    fn a_word_start_follows_any_character_that_is_no_letter_or_digit() {
        let query = Query::new("fi");
        assert_eq!(placement(&fold("Wi-Fi"), "fi"), Some(Placement::WordStart));
        assert_eq!(placement(&fold("(fi)"), "fi"), Some(Placement::WordStart));
        assert_eq!(placement(&fold("wifi"), "fi"), Some(Placement::Inside));
        assert!(query.matches("Wi-Fi"));
    }

    #[test]
    fn a_hyphen_is_a_break_between_words_or_nothing_at_all() {
        let wifi = Query::new("wifi").rank("Wi-Fi").unwrap();
        assert_eq!(wifi.whole, Some(Placement::Exact), "{wifi:?}");
        assert_eq!(Query::new("wi fi").rank("Wi-Fi"), Some(wifi));
        assert_eq!(Query::new("Wi-Fi").words(), ["wi", "fi"]);
        assert!(Query::new("wifi pass").matches("Wi-Fi passphrase"));
        assert!(Query::new("passphrase wi-fi").matches("Wi-Fi passphrase"));
        let fi = Query::new("fi").rank("Wi-Fi").unwrap();
        assert_eq!(fi.whole, Some(Placement::WordStart), "{fi:?}");
        assert!(!Query::new("wifi").matches("Wired fibre"));
    }
}
