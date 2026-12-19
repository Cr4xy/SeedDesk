//! The characters an app title may not hold: each draws nothing, or changes
//! how the text around it reads, so a title holding one could pass for
//! another app's.
//!
//! The table is every character of general category Cf, Zl or Zp, every Zs
//! but U+0020 SPACE, and every default-ignorable code point (the
//! bidirectional controls U+200E-U+200F, U+202A-U+202E and U+2066-U+2069
//! among them), as Unicode 15.0 assigns them. `scripts/app_catalog.py`
//! refuses the same characters through Python's `unicodedata`, and
//! `tests/vm/test_app_catalog.py` holds this table, and its copy in
//! `seeddesk-asset-repositories`, to it.

use std::cmp::Ordering;

/// Inclusive ranges, ascending and apart.
const INVISIBLE: &[(char, char)] = &[
    ('\u{a0}', '\u{a0}'),
    ('\u{ad}', '\u{ad}'),
    ('\u{34f}', '\u{34f}'),
    ('\u{600}', '\u{605}'),
    ('\u{61c}', '\u{61c}'),
    ('\u{6dd}', '\u{6dd}'),
    ('\u{70f}', '\u{70f}'),
    ('\u{890}', '\u{891}'),
    ('\u{8e2}', '\u{8e2}'),
    ('\u{115f}', '\u{1160}'),
    ('\u{1680}', '\u{1680}'),
    ('\u{17b4}', '\u{17b5}'),
    ('\u{180b}', '\u{180f}'),
    ('\u{2000}', '\u{200f}'),
    ('\u{2028}', '\u{202f}'),
    ('\u{205f}', '\u{206f}'),
    ('\u{3000}', '\u{3000}'),
    ('\u{3164}', '\u{3164}'),
    ('\u{fe00}', '\u{fe0f}'),
    ('\u{feff}', '\u{feff}'),
    ('\u{ffa0}', '\u{ffa0}'),
    ('\u{fff0}', '\u{fffb}'),
    ('\u{110bd}', '\u{110bd}'),
    ('\u{110cd}', '\u{110cd}'),
    ('\u{13430}', '\u{1343f}'),
    ('\u{1bca0}', '\u{1bca3}'),
    ('\u{1d173}', '\u{1d17a}'),
    ('\u{e0000}', '\u{e0fff}'),
];

/// Whether `character` is one an app title may not hold.
#[must_use]
pub(crate) fn is_invisible(character: char) -> bool {
    INVISIBLE
        .binary_search_by(|&(low, high)| {
            if high < character {
                Ordering::Less
            } else if low > character {
                Ordering::Greater
            } else {
                Ordering::Equal
            }
        })
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ranges_ascend_apart_and_hold_what_titles_may_not() {
        for pair in INVISIBLE.windows(2) {
            assert!(pair[0].0 <= pair[0].1 && u32::from(pair[0].1) + 1 < u32::from(pair[1].0));
        }
        for character in [
            '\u{a0}',
            '\u{ad}',
            '\u{200b}',
            '\u{200e}',
            '\u{2028}',
            '\u{2029}',
            '\u{202e}',
            '\u{2066}',
            '\u{2069}',
            '\u{3000}',
            '\u{fe0f}',
            '\u{feff}',
            '\u{e0001}',
        ] {
            assert!(is_invisible(character), "{character:?}");
        }
        for character in [
            ' ',
            'a',
            'Z',
            '\u{e9}',
            '\u{df}',
            '\u{430}',
            '\u{4e2d}',
            '\u{1f600}',
        ] {
            assert!(!is_invisible(character), "{character:?}");
        }
    }
}
