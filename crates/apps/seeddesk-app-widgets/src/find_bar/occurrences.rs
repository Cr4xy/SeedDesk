//! Exact-phrase matcher sharing crate::search::fold (unlike search::Query), returning byte ranges
//! in the original text—never the folded copy, since folding changes byte lengths ("ß", decomposed
//! "é") while windows scroll/highlight original offsets.

use std::ops::Range;

use crate::search;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Options {
    /// Every character exactly as typed: case and accents both matter.
    pub match_case: bool,
    /// Only an occurrence standing as a whole word, with no letter, digit or
    /// underscore right before or after it.
    pub whole_word: bool,
}

/// Non-overlapping byte ranges of needle in haystack (in order, on char boundaries; next search
/// starts after the prior match's end); empty needle returns none.
#[must_use]
pub fn occurrences(haystack: &str, needle: &str, options: Options) -> Vec<Range<usize>> {
    if needle.is_empty() || haystack.is_empty() {
        return Vec::new();
    }
    let found = if options.match_case {
        exact(haystack, needle)
    } else {
        folded(haystack, needle)
    };
    if !options.whole_word {
        return found;
    }
    found
        .into_iter()
        .filter(|range| stands_alone(haystack, range))
        .collect()
}

/// Which occurrences a worker's search keeps when there may be more of them
/// than a window can use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Keep {
    All,
    First(usize),
    Last(usize),
}

struct Kept {
    keep: Keep,
    found: std::collections::VecDeque<Range<usize>>,
    more: bool,
}

impl Kept {
    fn new(keep: Keep) -> Self {
        Self {
            keep,
            found: std::collections::VecDeque::new(),
            more: false,
        }
    }

    /// Take one more occurrence; false once nothing further can be kept.
    fn push(&mut self, range: Range<usize>) -> bool {
        match self.keep {
            Keep::All => self.found.push_back(range),
            Keep::First(most) => {
                if self.found.len() == most {
                    self.more = true;
                    return false;
                }
                self.found.push_back(range);
            }
            Keep::Last(0) => {
                self.more = true;
                return false;
            }
            Keep::Last(most) => {
                if self.found.len() == most {
                    self.found.pop_front();
                    self.more = true;
                }
                self.found.push_back(range);
            }
        }
        true
    }
}

/// Worker matcher with cancellation between bounded folding and scanning
/// chunks. Answers the occurrences `keep` asks for, and whether there were
/// more than it kept. Only those are ever held, however many the text has.
/// Only `scope` is looked through, while whole words are told by all of `whole`.
pub(super) fn cancellable(
    whole: &str,
    scope: Range<usize>,
    needle: &str,
    options: Options,
    keep: Keep,
    cancel: &impl Fn() -> bool,
) -> Option<(Vec<Range<usize>>, bool)> {
    if cancel() {
        return None;
    }
    let from = scope.start;
    let haystack = whole.get(scope).unwrap_or("");
    if needle.is_empty() || haystack.is_empty() {
        return Some((Vec::new(), false));
    }
    let mut kept = Kept::new(keep);
    let mut accept = |range: Range<usize>| {
        let range = from + range.start..from + range.end;
        if options.whole_word && !stands_alone(whole, &range) {
            return true;
        }
        kept.push(range)
    };
    if options.match_case {
        chunks(haystack, needle, cancel, &mut accept)?;
    } else {
        let needle = search::fold(needle);
        if needle.is_empty() {
            return Some((Vec::new(), false));
        }
        let text = Folded::checked(haystack, cancel)?;
        let mut last_end = None;
        chunks(&text.text, &needle, cancel, &mut |range: Range<usize>| {
            let range = text.start(range.start)..text.end(range.end);
            // Inside one character's folded letters, found once.
            if last_end.is_some_and(|end| range.start < end) {
                return true;
            }
            last_end = Some(range.end);
            accept(range)
        })?;
    }
    if cancel() {
        None
    } else {
        Some((kept.found.into(), kept.more))
    }
}

/// Hand every place `needle` stands in `text` to `found`, in order and
/// never overlapping, a bounded chunk at a time, until `found` answers false.
/// Nothing when cancelled.
fn chunks(
    text: &str,
    needle: &str,
    cancel: &impl Fn() -> bool,
    found: &mut impl FnMut(Range<usize>) -> bool,
) -> Option<()> {
    let mut at = 0;
    while at < text.len() {
        if cancel() {
            return None;
        }
        let mut stop = (at + 64 * 1024).min(text.len());
        while !text.is_char_boundary(stop) {
            stop += 1;
        }
        let mut end = stop.saturating_add(needle.len()).min(text.len());
        while !text.is_char_boundary(end) {
            end += 1;
        }
        let mut next = stop;
        for (offset, _) in text[at..end].match_indices(needle) {
            let start = at + offset;
            if start >= stop {
                break;
            }
            next = next.max(start + needle.len());
            if !found(start..start + needle.len()) {
                return Some(());
            }
        }
        at = next;
    }
    Some(())
}

fn exact(haystack: &str, needle: &str) -> Vec<Range<usize>> {
    haystack
        .match_indices(needle)
        .map(|(at, _)| at..at + needle.len())
        .collect()
}

fn folded(haystack: &str, needle: &str) -> Vec<Range<usize>> {
    let needle = search::fold(needle);
    if needle.is_empty() {
        return Vec::new();
    }
    let text = Folded::new(haystack);
    let mut found: Vec<Range<usize>> = Vec::new();
    for (at, _) in text.text.match_indices(needle.as_str()) {
        let range = text.start(at)..text.end(at + needle.len());
        // A needle standing inside one character's folded letters — "s" in
        // the "ss" of "ß" — finds that whole character, once.
        if found.last().is_none_or(|last| range.start >= last.end) {
            found.push(range);
        }
    }
    found
}

fn stands_alone(haystack: &str, range: &Range<usize>) -> bool {
    let before = haystack[..range.start].chars().next_back();
    let after = haystack[range.end..].chars().next();
    !before.is_some_and(is_word) && !after.is_some_and(is_word)
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

struct Folded {
    text: String,
    /// Every changed character, in order. Characters between two of them
    /// fold to themselves, byte for byte, so an offset between them moves by
    /// whatever the changes before it moved it by.
    changes: Vec<Change>,
}

struct Change {
    folded: Range<usize>,
    original: Range<usize>,
}

impl Folded {
    fn new(original: &str) -> Self {
        Self::checked(original, &|| false).expect("uncancelled folding")
    }
    fn checked(original: &str, cancel: &impl Fn() -> bool) -> Option<Self> {
        let mut text = String::with_capacity(original.len());
        let mut changes = Vec::new();
        let mut buffer = [0; 4];
        let mut checkpoint = 0;
        for (at, c) in original.char_indices() {
            if at >= checkpoint {
                if cancel() {
                    return None;
                }
                checkpoint = at + 4096;
            }
            if c.is_ascii() {
                text.push(c.to_ascii_lowercase());
                continue;
            }
            let written: &str = c.encode_utf8(&mut buffer);
            let folded = search::fold(written);
            let start = text.len();
            text.push_str(&folded);
            if folded != written {
                changes.push(Change {
                    folded: start..text.len(),
                    original: at..at + c.len_utf8(),
                });
            }
        }
        Some(Self { text, changes })
    }

    fn change_before(&self, folded: usize) -> Option<&Change> {
        let after = self
            .changes
            .partition_point(|change| change.folded.start <= folded);
        after.checked_sub(1).map(|index| &self.changes[index])
    }

    /// Where the character holding the folded byte at `folded` begins in the
    /// original text.
    fn start(&self, folded: usize) -> usize {
        match self.change_before(folded) {
            Some(change) if folded < change.folded.end => change.original.start,
            Some(change) => change.original.end + (folded - change.folded.end),
            None => folded,
        }
    }

    /// Where the character holding the folded byte just before `folded` ends
    /// in the original text, with any accent written after it as a separate
    /// mark, which belongs to its letter.
    fn end(&self, folded: usize) -> usize {
        let last = folded - 1;
        let mut end = match self.change_before(last) {
            Some(change) if last < change.folded.end => change.original.end,
            Some(change) => change.original.end + (folded - change.folded.end),
            None => folded,
        };
        let marks = self
            .changes
            .partition_point(|change| change.folded.start < folded);
        for change in &self.changes[marks..] {
            if !change.folded.is_empty() || change.original.start != end {
                break;
            }
            end = change.original.end;
        }
        end
    }
}

#[cfg(test)]
mod tests {
    use super::{cancellable, occurrences, Keep, Options};

    fn found<'a>(haystack: &'a str, needle: &str, options: Options) -> Vec<&'a str> {
        occurrences(haystack, needle, options)
            .into_iter()
            .map(|range| &haystack[range])
            .collect()
    }

    fn ranges(haystack: &str, needle: &str, options: Options) -> Vec<(usize, usize)> {
        occurrences(haystack, needle, options)
            .into_iter()
            .map(|range| (range.start, range.end))
            .collect()
    }

    const ANY: Options = Options {
        match_case: false,
        whole_word: false,
    };
    const CASE: Options = Options {
        match_case: true,
        whole_word: false,
    };
    const WORD: Options = Options {
        match_case: false,
        whole_word: true,
    };

    #[test]
    fn a_scope_is_searched_by_itself_and_its_words_by_what_stands_around_it() {
        let within = |text: &str, scope: std::ops::Range<usize>, needle: &str, options| {
            cancellable(text, scope, needle, options, Keep::All, &|| false)
                .unwrap()
                .0
                .into_iter()
                .map(|range| (range.start, range.end))
                .collect::<Vec<_>>()
        };
        let text = "é cat concat cat";
        assert_eq!(within(text, 3..13, "cat", CASE), [(3, 6), (10, 13)]);
        assert_eq!(within(text, 4..13, "cat", CASE), [(10, 13)]);
        assert_eq!(within(text, 10..17, "cat", WORD), [(14, 17)]);
        assert_eq!(within("CAFÉ café", 6..11, "cafe", ANY), [(6, 11)]);
        // Places are counted from where the scope starts, not from where the text does.
        assert_eq!(within("aaaaa", 1..5, "aa", CASE), [(1, 3), (3, 5)]);
        assert!(within(text, 1..5, "c", CASE).is_empty(), "inside a letter");
    }

    #[test]
    fn a_phrase_is_found_everywhere_it_stands_and_never_twice_over() {
        assert_eq!(
            ranges("one two one two one", "one", ANY),
            vec![(0, 3), (8, 11), (16, 19)]
        );
        assert_eq!(ranges("aaaa", "aa", ANY), vec![(0, 2), (2, 4)]);
        assert_eq!(ranges("abc", "z", ANY), Vec::new());
        assert_eq!(ranges("abc", "", ANY), Vec::new());
        assert_eq!(ranges("", "a", ANY), Vec::new());
        assert_eq!(
            found("two words, words two", "words two", ANY),
            ["words two"],
            "a phrase is looked for as typed, not word by word"
        );
    }

    #[test]
    fn case_and_accents_do_not_matter_until_case_is_asked_to() {
        assert_eq!(found("Cat cat CAT", "cat", ANY).len(), 3);
        assert_eq!(ranges("Cat cat CAT", "cat", CASE), vec![(4, 7)]);
        assert_eq!(found("Le Café, le cafe", "CAFE", ANY), ["Café", "cafe"]);
        assert_eq!(found("Le Café, le cafe", "café", CASE), Vec::<&str>::new());
        assert_eq!(found("Le Café, le cafe", "Café", CASE), ["Café"]);
        assert_eq!(
            found("Dvořák", "dvorak", ANY),
            ["Dvořák"],
            "the same letters a search field folds"
        );
    }

    #[test]
    fn an_occurrence_is_a_range_of_the_text_as_it_stands() {
        let text = "über die Brücke";
        assert_eq!(text.len(), 17, "two of its characters are two bytes wide");
        assert_eq!(ranges(text, "die", ANY), vec![(6, 9)]);
        assert_eq!(ranges(text, "ÜBER", ANY), vec![(0, 5)]);
        assert_eq!(ranges(text, "brucke", ANY), vec![(10, 17)]);
        assert_eq!(ranges(text, "brücke", CASE), Vec::new());
        assert_eq!(ranges(text, "Brücke", CASE), vec![(10, 17)]);
    }

    #[test]
    fn a_letter_folded_into_two_is_found_whole() {
        assert_eq!(found("Hauptstraße 4", "strasse", ANY), ["straße"]);
        assert_eq!(
            found("Straße", "s", ANY),
            ["S", "ß"],
            "half of a letter's folded form finds the letter, once"
        );
        assert_eq!(found("Ærø", "aero", ANY), ["Ærø"]);
    }

    #[test]
    fn an_accent_written_as_its_own_mark_stays_with_its_letter() {
        let text = "Cafe\u{301} au lait";
        assert_eq!(found(text, "café", ANY), ["Cafe\u{301}"]);
        assert_eq!(found(text, "cafe", ANY), ["Cafe\u{301}"]);
        assert_eq!(found(text, "au", ANY), ["au"]);
        assert_eq!(
            found("e\u{301}x", "x", ANY),
            ["x"],
            "a mark before an occurrence is not part of it"
        );
    }

    #[test]
    fn a_whole_word_has_nothing_of_a_word_on_either_side() {
        let text = "cat catalog concat cat_name (cat) Cat.";
        assert_eq!(
            ranges(text, "cat", WORD),
            vec![(0, 3), (29, 32), (34, 37)],
            "{:?}",
            found(text, "cat", WORD)
        );
        assert_eq!(found("über übermut", "über", WORD), ["über"]);
        assert_eq!(found("x1 x 1x", "x", WORD), ["x"]);
        assert_eq!(
            found(
                "Cat cat",
                "cat",
                Options {
                    match_case: true,
                    whole_word: true
                }
            ),
            ["cat"]
        );
    }

    #[test]
    fn a_needle_of_marks_alone_finds_nothing() {
        assert_eq!(ranges("e\u{301}", "\u{301}", ANY), Vec::new());
        assert_eq!(
            ranges("e\u{301}", "\u{301}", CASE),
            vec![(1, 3)],
            "although exactly as typed it is there"
        );
    }

    #[test]
    fn text_outside_latin_is_found_at_its_own_offsets() {
        let text = "東京と大阪、東京タワー";
        assert_eq!(found(text, "東京", ANY), ["東京", "東京"]);
        assert_eq!(ranges(text, "大阪", ANY), vec![(9, 15)]);
        assert_eq!(found("ΑΘΗΝΑ αθηνα", "αθηνα", ANY).len(), 2);
    }

    #[test]
    fn a_capped_search_keeps_exactly_the_ends_an_uncapped_one_finds() {
        let text = "Straße strasse STRASSE ß s cat cat_s s_cat s ss Ss sS e\u{301}s";
        for options in [
            ANY,
            CASE,
            WORD,
            Options {
                match_case: true,
                whole_word: true,
            },
        ] {
            for needle in ["s", "ss", "strasse", "cat"] {
                let all = occurrences(text, needle, options);
                for most in 0..all.len() + 2 {
                    let capped = all.len() > most;
                    assert_eq!(
                        cancellable(
                            text,
                            0..text.len(),
                            needle,
                            options,
                            Keep::First(most),
                            &|| false
                        ),
                        Some((all[..most.min(all.len())].to_vec(), capped)),
                        "first {most} of {needle:?} with {options:?}"
                    );
                    assert_eq!(
                        cancellable(
                            text,
                            0..text.len(),
                            needle,
                            options,
                            Keep::Last(most),
                            &|| false
                        ),
                        Some((all[all.len() - most.min(all.len())..].to_vec(), capped)),
                        "last {most} of {needle:?} with {options:?}"
                    );
                }
                assert_eq!(
                    cancellable(text, 0..text.len(), needle, options, Keep::All, &|| false),
                    Some((all, false))
                );
            }
        }
    }

    #[test]
    fn a_search_reading_down_stops_once_it_has_what_it_keeps() {
        // Megabytes of matches: keeping the first few reads one chunk, where
        // keeping them all reads every chunk.
        let text = "a".repeat(1024 * 1024);
        let chunks = |keep| {
            let asked = std::cell::Cell::new(0);
            let (found, more) = cancellable(&text, 0..text.len(), "a", CASE, keep, &|| {
                asked.set(asked.get() + 1);
                false
            })
            .expect("not cancelled");
            (found.len(), more, asked.get())
        };
        let (kept, more, first) = chunks(Keep::First(3));
        assert_eq!((kept, more), (3, true));
        let (kept, more, last) = chunks(Keep::Last(3));
        assert_eq!((kept, more), (3, true));
        assert!(first < last, "{first} checks against {last}");
    }
}
