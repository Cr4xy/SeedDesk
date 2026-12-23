//! Only http/https are recognized so terminal output cannot invoke arbitrary URI handlers.

use crate::app::Spot;
use crate::colour::Attributes;
use crate::grid::Cluster;
use crate::screen::Screen;
use seeddesk_app_drawing::widget_source;

pub const LINK_DEFINITION: seeddesk_app_drawing::widget::WidgetSource = widget_source!(Definition);

/// Max wrapped rows joined on either side of the pointer; bounds hover work so a screenful of
/// wrapped output is not walked.
const MAX_WRAPPED_ROWS: usize = 8;

/// The longest address that is recognised, in characters. Far above any
/// address a person wrote and far below the megabyte a program can put on one
/// wrapped line.
const MAX_ADDRESS_CHARACTERS: usize = 2048;

/// The two schemes a click follows, each spelled in either case.
const SCHEMES: [&str; 2] = ["https://", "http://"];

/// The punctuation that holds one word to the next inside an address, which is
/// what tells `http` written mid-word from an address that begins one.
const JOINING_CHARACTERS: &str = "/:._-@~%+&=?#";

/// One address on the screen, named the way a selection names its ends: the
/// cell it starts at, and the cell one past its last.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub start: Spot,
    pub end: Spot,
    pub address: String,
    /// True for explicit `OSC 8` hyperlinks whose display text can differ from `address`.
    pub explicit: bool,
}

impl Link {
    #[must_use]
    pub fn holds(&self, line: u64, column: usize, logical_columns: usize) -> bool {
        let here = Spot { line, column };
        column < logical_columns && here >= self.start && here < self.end
    }
}

struct Placed {
    character: char,
    start: Spot,
    /// One cell past this character, which is two cells on from `start` for a
    /// double-width one.
    end: Spot,
}

/// Characters read on either side of the pointer: covers MAX_ADDRESS_CHARACTERS plus the preceding
/// word-boundary character, avoiding wasted reads beyond any reachable address.
const READ_AROUND: usize = MAX_ADDRESS_CHARACTERS + 2;

/// Returns the address at (line, column), preferring explicit `OSC 8` hyperlinks and falling back
/// to visible plain-text http/https URLs. Concealed cells never yield links.
#[must_use]
pub fn at(screen: &Screen, line: u64, column: usize) -> Option<Link> {
    let row = screen.row_of(line)?;
    if let Some(link) = explicit_at(screen, row, line, column) {
        return Some(link);
    }
    let (first, last, unread_before, unread_after) = wrapped_rows(screen, row)?;
    let mut clusters = Vec::new();
    let mut here = None;
    for row in first..=last {
        let Some(content) = screen.line(row) else {
            break;
        };
        let number = screen.number_of(row);
        for cluster in content.clusters(0, content.logical_columns()) {
            if number == line && (cluster.column..cluster.column + cluster.span).contains(&column) {
                here = Some(clusters.len());
            }
            let concealed = content
                .cell(cluster.column)
                .style
                .attributes
                .holds(Attributes::HIDDEN);
            clusters.push((number, cluster, concealed));
        }
    }
    let here = here?;
    let place = |(number, cluster, concealed): &(u64, Cluster<'_>, bool)| {
        let start = Spot {
            line: *number,
            column: cluster.column,
        };
        let end = Spot {
            line: *number,
            column: cluster.column + cluster.span,
        };
        let characters: Vec<char> = if *concealed {
            vec![' ']
        } else {
            cluster.scalars().collect()
        };
        characters.into_iter().map(move |character| Placed {
            character,
            start,
            end,
        })
    };
    let mut before = Vec::new();
    let mut cut_before = unread_before;
    for cluster in clusters[..here].iter().rev() {
        if before.len() >= READ_AROUND {
            cut_before = true;
            break;
        }
        before.extend(place(cluster).rev());
    }
    let mut placed: Vec<Placed> = before.into_iter().rev().collect();
    let index = placed.len();
    let mut cut_after = unread_after;
    for cluster in &clusters[here..] {
        if placed.len() - index > READ_AROUND {
            cut_after = true;
            break;
        }
        placed.extend(place(cluster));
    }
    let characters = placed
        .iter()
        .map(|placed| placed.character)
        .collect::<Vec<_>>();
    let (start, end) = address_around(&characters, index)?;
    // Reject URLs touching a truncation boundary so a clipped prefix/suffix cannot open the wrong
    // target.
    if (cut_after && end == characters.len()) || (cut_before && start == 0) {
        return None;
    }
    Some(Link {
        start: placed[start].start,
        end: placed[end - 1].end,
        address: characters[start..end].iter().collect(),
        explicit: false,
    })
}

fn explicit_at(screen: &Screen, row: usize, line: u64, column: usize) -> Option<Link> {
    let first_visible = screen.first_visible_row();
    let visible_end = (first_visible + screen.rows).min(screen.total_rows());
    if row < first_visible || row >= visible_end {
        return None;
    }
    let content = screen.line(row)?;
    if column >= content.logical_columns()
        || content
            .cell(column)
            .style
            .attributes
            .holds(Attributes::HIDDEN)
    {
        return None;
    }
    let link_id = content.link_at(column);
    let target = screen.link_target(link_id)?;
    let matches_link = |other_id: u32| -> bool {
        if other_id == 0 {
            return false;
        }
        if other_id == link_id {
            return true;
        }
        target.id.is_some() && screen.link_target(other_id) == Some(target)
    };

    let (mut start_row, mut start_col) = (row, column);
    while start_col > 0 && matches_link(content.link_at(start_col - 1)) {
        start_col -= 1;
    }
    if start_col == 0 {
        while start_row > first_visible {
            let prev = screen.line(start_row - 1)?;
            let prev_cols = prev.logical_columns();
            if !prev.wrapped || prev_cols == 0 || !matches_link(prev.link_at(prev_cols - 1)) {
                break;
            }
            start_row -= 1;
            let mut col = prev_cols - 1;
            while col > 0 && matches_link(prev.link_at(col - 1)) {
                col -= 1;
            }
            start_col = col;
            if start_col > 0 {
                break;
            }
        }
    }

    let (mut end_row, mut end_col) = (row, column + 1);
    let cols = content.logical_columns();
    while end_col < cols && matches_link(content.link_at(end_col)) {
        end_col += 1;
    }
    if end_col == cols && content.wrapped {
        while end_row + 1 < visible_end {
            let next = screen.line(end_row + 1)?;
            let next_cols = next.logical_columns();
            if next_cols == 0 || !matches_link(next.link_at(0)) {
                break;
            }
            end_row += 1;
            let mut col = 1;
            while col < next_cols && matches_link(next.link_at(col)) {
                col += 1;
            }
            end_col = col;
            if end_col < next_cols || !next.wrapped {
                break;
            }
        }
    }

    let _ = line;
    Some(Link {
        start: Spot {
            line: screen.number_of(start_row),
            column: start_col,
        },
        end: Spot {
            line: screen.number_of(end_row),
            column: end_col,
        },
        address: target.uri.clone(),
        explicit: true,
    })
}

/// Returns (first, last, unread_before, unread_after) for the wrapped line at row (or None if
/// off-screen), bounded by MAX_WRAPPED_ROWS and visible rows.
fn wrapped_rows(screen: &Screen, row: usize) -> Option<(usize, usize, bool, bool)> {
    let top = screen.first_visible_row();
    let bottom = top + screen.rows.saturating_sub(1);
    if !(top..=bottom).contains(&row) {
        return None;
    }
    let mut first = row;
    while first > top
        && row - first < MAX_WRAPPED_ROWS
        && screen.line(first - 1).is_some_and(|line| line.wrapped)
    {
        first -= 1;
    }
    let mut last = row;
    while last - row < MAX_WRAPPED_ROWS
        && last < bottom
        && last + 1 < screen.total_rows()
        && screen.line(last).is_some_and(|line| line.wrapped)
    {
        last += 1;
    }
    let unread_before = first
        .checked_sub(1)
        .and_then(|before| screen.line(before))
        .is_some_and(|line| line.wrapped);
    let unread_after = screen.line(last).is_some_and(|line| line.wrapped);
    Some((first, last, unread_before, unread_after))
}

/// Returns the span of the address covering index; because nested http:// does not start a separate
/// address, the first one reaching index is unique.
fn address_around(characters: &[char], index: usize) -> Option<(usize, usize)> {
    if index >= characters.len() {
        return None;
    }
    (0..=index)
        .filter(|start| begins_address(characters, *start))
        .find_map(|start| {
            address_end(characters, start)
                .filter(|end| index < *end)
                .map(|end| (start, end))
        })
}

fn begins_address(characters: &[char], index: usize) -> bool {
    if !SCHEMES
        .iter()
        .any(|scheme| begins_with_ignoring_case(&characters[index..], scheme))
    {
        return false;
    }
    // An address begins a word. Anything else with `http` inside it — a longer
    // word, a path, an address already being read — is that thing.
    !index
        .checked_sub(1)
        .and_then(|before| characters.get(before))
        .is_some_and(|before| before.is_alphanumeric() || JOINING_CHARACTERS.contains(*before))
}

fn begins_with_ignoring_case(characters: &[char], scheme: &str) -> bool {
    let mut written = scheme.chars();
    characters
        .iter()
        .zip(&mut written)
        .all(|(character, expected)| character.eq_ignore_ascii_case(&expected))
        && written.next().is_none()
}

fn address_end(characters: &[char], start: usize) -> Option<usize> {
    let mut end = start;
    while characters
        .get(end)
        .is_some_and(|character| !separates(*character))
    {
        end += 1;
        if end - start > MAX_ADDRESS_CHARACTERS {
            // A run this long is not an address anybody wrote, and opening a
            // shortened one would open somewhere else than the screen says.
            return None;
        }
    }
    // Counts excess closing over opening delimiters once so trailing-bracket trimming stays O(n).
    let (mut parentheses, mut brackets, mut braces) = characters[start..end].iter().fold(
        (0_isize, 0_isize, 0_isize),
        |(parentheses, brackets, braces), character| match character {
            '(' => (parentheses - 1, brackets, braces),
            ')' => (parentheses + 1, brackets, braces),
            '[' => (parentheses, brackets - 1, braces),
            ']' => (parentheses, brackets + 1, braces),
            '{' => (parentheses, brackets, braces - 1),
            '}' => (parentheses, brackets, braces + 1),
            _ => (parentheses, brackets, braces),
        },
    );
    while end > start {
        let last = characters[end - 1];
        let sentences = match last {
            '.' | ',' | ':' | ';' | '!' | '?' | '"' | '\'' | '*' | '_' | '~' => true,
            ')' => parentheses > 0,
            ']' => brackets > 0,
            '}' => braces > 0,
            _ => false,
        };
        if !sentences {
            break;
        }
        match last {
            ')' => parentheses -= 1,
            ']' => brackets -= 1,
            '}' => braces -= 1,
            _ => {}
        }
        end -= 1;
    }
    let scheme = SCHEMES
        .iter()
        .find(|scheme| begins_with_ignoring_case(&characters[start..], scheme))?;
    let host = start + scheme.chars().count();
    (host < end
        && characters
            .get(host)
            .is_some_and(|character| character.is_alphanumeric() || *character == '['))
    .then_some(end)
}

/// Whether a character ends an address rather than being part of one. A cell
/// holding a space is what a terminal writes where a program wrote nothing,
/// and the angle brackets are how an address is set apart in prose.
fn separates(character: char) -> bool {
    character.is_whitespace() || character.is_control() || matches!(character, '<' | '>' | '`')
}

#[cfg(test)]
mod tests {
    use super::{address_around, at, Link};
    use crate::app::Spot;
    use crate::screen::Screen;

    #[test]
    fn decomposed_address_scalars_share_their_head_span() {
        let mut screen = Screen::new(40, 2);
        screen.feed("https://example.test/cafe\u{301}".as_bytes());
        let link = at(&screen, screen.number_of(0), 24).unwrap();
        assert_eq!(link.address, "https://example.test/cafe\u{301}");
        assert_eq!(link.end.column, 25);
    }

    fn around(text: &str, index: usize) -> Option<String> {
        let characters = text.chars().collect::<Vec<_>>();
        address_around(&characters, index)
            .map(|(start, end)| characters[start..end].iter().collect())
    }

    /// `text` without its one `@`, and where that mark stood: the tests point
    /// at the character written straight after it rather than counting to it.
    fn marked(text: &str) -> (String, usize) {
        let index = text
            .chars()
            .position(|character| character == '@')
            .expect("a mark");
        (text.replace('@', ""), index)
    }

    fn found(text: &str) -> Option<String> {
        let (text, index) = marked(text);
        around(&text, index)
    }

    #[test]
    fn an_address_is_read_out_of_the_words_around_it() {
        assert_eq!(
            found("see http://exa@mple.com/a for more"),
            Some("http://example.com/a".to_owned())
        );
        assert_eq!(
            found("htt@ps://example.com"),
            Some("https://example.com".to_owned())
        );
        assert_eq!(
            found("HTTPS://EXAM@PLE.COM/x"),
            Some("HTTPS://EXAMPLE.COM/x".to_owned())
        );
    }

    #[test]
    fn only_the_two_schemes_a_page_is_named_with_are_followed() {
        for other in [
            "file:///etc/pas@swd",
            "ftp://example.c@om",
            "javascript:aler@t(1)",
            "mailto:someone@e@xample.com",
        ] {
            assert_eq!(found(other), None, "{other} was taken for a web address");
        }
    }

    #[test]
    fn an_address_has_to_begin_a_word_and_name_a_host() {
        assert_eq!(found("nothttp://exa@mple.com"), None);
        assert_eq!(
            found("https://example.com/http://in@ner"),
            Some("https://example.com/http://inner".to_owned())
        );
        assert_eq!(found("http@://"), None);
        assert_eq!(found("https://@ /x"), None);
        assert_eq!(found("https://@?query"), None);
    }

    #[test]
    fn the_sentence_around_an_address_keeps_its_own_punctuation() {
        assert_eq!(
            found("Read https://example.com/pa@ge."),
            Some("https://example.com/page".to_owned())
        );
        assert_eq!(
            found("(see https://example.com/@a)"),
            Some("https://example.com/a".to_owned())
        );
        assert_eq!(
            found("https://example.com/a_(b@)"),
            Some("https://example.com/a_(b)".to_owned())
        );
        assert_eq!(
            found("<https://example.com/@a>"),
            Some("https://example.com/a".to_owned())
        );
        assert_eq!(
            found("`https://example.com/@a`"),
            Some("https://example.com/a".to_owned())
        );
        assert_eq!(
            found("{url: https://example.com/@a}"),
            Some("https://example.com/a".to_owned())
        );
        assert_eq!(
            found("https://example.com/{i@d}"),
            Some("https://example.com/{id}".to_owned())
        );
    }

    #[test]
    fn pointing_at_the_punctuation_an_address_gave_back_finds_no_address() {
        let (text, index) = marked("Read https://example.com/page@.");
        assert_eq!(around(&text, index), None);
    }

    #[test]
    fn an_address_wrapped_over_two_rows_is_one_address() {
        let mut screen = Screen::new(20, 4);
        screen.feed(b"https://example.com/abcd rest");
        let link = at(&screen, 0, 5).expect("the address the pointer is on");
        assert_eq!(link.address, "https://example.com/abcd");
        assert_eq!(link.start, Spot { line: 0, column: 0 });
        assert_eq!(link.end, Spot { line: 1, column: 4 });
        assert!(
            link.holds(0, 19, screen.line(0).unwrap().logical_columns()),
            "the last cell of the first row"
        );
        assert!(
            link.holds(1, 0, screen.line(1).unwrap().logical_columns()),
            "the first cell of the second row"
        );
        assert!(
            !link.holds(1, 4, screen.line(1).unwrap().logical_columns()),
            "the space after the address"
        );

        assert_eq!(at(&screen, 1, 2).as_ref(), Some(&link));
    }

    #[test]
    fn two_rows_that_are_not_one_line_are_not_joined() {
        let mut screen = Screen::new(40, 4);
        screen.feed(b"https://example.com/a\r\nbcd");
        let link = at(&screen, 0, 5).expect("an address");
        assert_eq!(link.address, "https://example.com/a");
        assert_eq!(at(&screen, 1, 1), None);
    }

    #[test]
    fn an_early_wide_glyph_wrap_skips_padding_but_keeps_both_glyph_cells() {
        let mut screen = Screen::new(20, 4);
        screen.feed("https://example.co/漢x rest".as_bytes());
        let link = at(&screen, 0, 5).expect("the whole address");
        assert_eq!(link.address, "https://example.co/漢x");
        assert_eq!(link.start, Spot { line: 0, column: 0 });
        assert_eq!(link.end, Spot { line: 1, column: 3 });
        let end = screen.line(0).unwrap().logical_columns();
        assert_eq!(end, 19);
        assert!(link.holds(0, 18, end));
        assert!(!link.holds(0, 19, end));
        assert_eq!(at(&screen, 0, 19), None);
        for column in 0..3 {
            assert_eq!(at(&screen, 1, column).as_ref(), Some(&link));
            assert!(link.holds(1, column, screen.line(1).unwrap().logical_columns()));
        }
        assert_eq!(at(&screen, 1, 3), None);
    }

    #[test]
    fn widening_a_wrapped_address_does_not_insert_blanks_into_it() {
        let mut screen = Screen::new(20, 4);
        screen.feed(b"https://example.com/abcd rest");
        screen.resize(40, 4);
        let link = at(&screen, 0, 5).expect("the whole address");
        assert_eq!(link.address, "https://example.com/abcd");
        assert_eq!(link.start, Spot { line: 0, column: 0 });
        assert_eq!(link.end, Spot { line: 1, column: 4 });
        let end = screen.line(0).unwrap().logical_columns();
        assert_eq!(end, 20);
        assert!(link.holds(0, 19, end));
        for column in 20..40 {
            assert_eq!(at(&screen, 0, column), None);
            assert!(!link.holds(0, column, end));
        }
        assert_eq!(at(&screen, 1, 2).as_ref(), Some(&link));
        assert_eq!(at(&screen, 1, 4), None);
    }

    #[test]
    fn a_printed_space_before_the_wrap_still_ends_the_address() {
        let mut screen = Screen::new(20, 4);
        screen.feed("https://example.co/ 漢x".as_bytes());
        for columns in [20, 40] {
            screen.resize(columns, 4);
            let link = at(&screen, 0, 5).expect("the address before the space");
            assert_eq!(link.address, "https://example.co/");
            assert_eq!(
                link.end,
                Spot {
                    line: 0,
                    column: 19
                }
            );
            assert_eq!(screen.line(0).unwrap().logical_columns(), 20);
            assert_eq!(at(&screen, 0, 19), None);
            assert_eq!(at(&screen, 1, 0), None);
        }
    }

    #[test]
    fn a_double_width_character_before_an_address_does_not_shift_it() {
        let mut screen = Screen::new(40, 4);
        screen.feed("漢 https://example.com/x".as_bytes());
        let link = at(&screen, 0, 8).expect("an address");
        assert_eq!(link.address, "https://example.com/x");
        assert_eq!(link.start, Spot { line: 0, column: 3 });
        assert_eq!(
            link.end,
            Spot {
                line: 0,
                column: 24
            }
        );
        assert!(!link.holds(0, 1, screen.line(0).unwrap().logical_columns()));
    }

    #[test]
    fn a_cell_outside_any_address_has_no_link() {
        let mut screen = Screen::new(40, 4);
        screen.feed(b"plain output with no address at all");
        assert_eq!(at(&screen, 0, 3), None);
        assert_eq!(at(&screen, 900, 0), None);
    }

    #[test]
    fn an_address_whose_tail_was_never_read_is_not_opened() {
        let mut screen = Screen::new(200, 60);
        let long = format!("https://example.com/{}", "a".repeat(4000));
        screen.feed(long.as_bytes());
        assert_eq!(at(&screen, 0, 5), None);
    }

    #[test]
    fn an_endless_run_of_address_characters_is_not_an_address() {
        let mut screen = Screen::new(4000, 4);
        let long = format!("https://example.com/{}", "a".repeat(2100));
        screen.feed(long.as_bytes());
        assert_eq!(at(&screen, 0, 5), None);
    }

    #[test]
    fn the_link_a_hit_reports_covers_only_its_own_cells() {
        let mut screen = Screen::new(40, 4);
        screen.feed(b"go https://example.com/a now");
        let link: Link = at(&screen, 0, 4).expect("an address");
        assert!(
            !link.holds(0, 2, screen.line(0).unwrap().logical_columns()),
            "the space before the address"
        );
        assert!(
            link.holds(0, 3, screen.line(0).unwrap().logical_columns()),
            "its first cell"
        );
        assert!(
            link.holds(0, 23, screen.line(0).unwrap().logical_columns()),
            "its last cell"
        );
        assert!(
            !link.holds(0, 24, screen.line(0).unwrap().logical_columns()),
            "the space after it"
        );
    }

    #[test]
    fn a_concealed_ending_is_not_part_of_the_address() {
        let mut screen = Screen::new(80, 4);
        screen.feed(b"https://trusted.example\x1b[8m.evil.example/\x1b[0m rest");
        let link = at(&screen, 0, 10).expect("the address that is shown");
        assert_eq!(link.address, "https://trusted.example");
        assert_eq!(
            link.end,
            Spot {
                line: 0,
                column: 23
            }
        );
    }

    #[test]
    fn a_concealed_beginning_does_not_make_the_shown_text_an_address() {
        let mut screen = Screen::new(80, 4);
        screen.feed(b"\x1b[8mhttps://evil.example/?\x1b[0mtrusted.example/x");
        assert_eq!(at(&screen, 0, 25), None);
    }

    #[test]
    fn an_address_whose_beginning_scrolled_out_of_view_is_not_opened() {
        let mut screen = Screen::new(20, 2);
        screen.feed(b"https://evil.example/https://ok.example\r\nnext");
        let shown = screen.number_of(screen.first_visible_row());
        assert_eq!(at(&screen, shown, 5), None);

        screen.scroll_view(1);
        let first = screen.number_of(screen.first_visible_row());
        let link = at(&screen, first + 1, 5).expect("the whole address in view");
        assert_eq!(link.address, "https://evil.example/https://ok.example");
    }

    #[test]
    fn an_address_whose_ending_is_below_the_view_is_not_opened() {
        let mut screen = Screen::new(20, 2);
        screen.feed(b"https://example.com/abcdefghijklmnopqrstuvwxyz\r\nmore\r\nmore");
        screen.scroll_view(isize::MAX);
        assert_eq!(screen.first_visible_row(), 0);
        let top = screen.number_of(screen.first_visible_row());
        assert_eq!(at(&screen, top, 5), None);
    }

    #[test]
    fn a_line_out_of_view_has_no_address() {
        let mut screen = Screen::new(40, 2);
        screen.feed(b"https://example.com/a\r\none\r\ntwo");
        assert_eq!(at(&screen, 0, 5), None);
    }

    #[test]
    fn the_longest_address_is_found_from_either_end_beside_heavy_text() {
        let mut screen = Screen::new(4000, 2);
        let marks = "a\u{301}\u{301}\u{301}".repeat(800);
        let address = format!("https://example.com/{}", "b".repeat(2048 - 20));
        screen.feed(format!("{marks} {address} {marks}").as_bytes());
        let first = 801;
        for column in [first, first + 2047] {
            let link = at(&screen, 0, column).expect("the whole address");
            assert_eq!(link.address, address);
            assert_eq!(
                link.start,
                Spot {
                    line: 0,
                    column: first
                }
            );
            assert_eq!(
                link.end,
                Spot {
                    line: 0,
                    column: first + 2048
                }
            );
        }
        assert_eq!(at(&screen, 0, 10), None);
    }

    #[test]
    fn explicit_osc8_links_resolve_custom_labels_wrapped_spans_and_ignore_concealed() {
        let mut screen = Screen::new(10, 4);
        screen.feed(
            b"see \x1b]8;;https://seeddesk.example/guide\x1b\\the long label\x1b]8;;\x1b\\ end\r\n\x1b[8m\x1b]8;;https://hidden.example\x1b\\secret\x1b]8;;\x1b\\\x1b[0m",
        );
        let link = at(&screen, 0, 5).expect("explicit OSC 8 link");
        assert!(link.explicit);
        assert_eq!(link.address, "https://seeddesk.example/guide");
        assert_eq!(link.start, Spot { line: 0, column: 4 });
        assert_eq!(link.end, Spot { line: 1, column: 8 });
        // Second row of the wrapped link resolves to the same full span.
        assert_eq!(at(&screen, 1, 2), Some(link));
        // Concealed OSC 8 link is never exposed.
        assert_eq!(at(&screen, 2, 1), None);
    }
}
