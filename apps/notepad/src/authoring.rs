//! Scope is an explicit half-open UTF-8 byte range (pass 0..text.len() for whole-doc); plans hold
//! ascending, nonoverlapping, non-noop edits on the original snapshot.
//! Callers must verify document/revision identity and apply edits end-to-start in one Undo
//! transaction; no document, worker, timer, or I/O is owned here.

use std::ops::Range;

use seeddesk_app_widgets::find_bar::occurrences;
pub use seeddesk_app_widgets::find_bar::Options as MatchOptions;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    pub range: Range<usize>,
    pub replacement: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditPlan {
    pub edits: Vec<Edit>,
    /// Changed matches for Replace; changed prefixes for Indent/Unindent;
    /// input records rewritten for Sort unique (zero when already unchanged).
    pub affected: usize,
    /// The requested scope, expanded to complete lines for line operations.
    pub scope: Range<usize>,
}

impl EditPlan {
    fn empty(scope: Range<usize>) -> Self {
        Self {
            edits: Vec::new(),
            affected: 0,
            scope,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthoringError {
    InvalidRange,
    NotCharBoundary,
    CurrentOutsideScope,
    /// An indentation prefix must contain one or more spaces or tabs only.
    InvalidIndent,
    /// The number of spaces removed by Unindent must be positive.
    InvalidTabWidth,
}

fn check_range(text: &str, range: &Range<usize>) -> Result<(), AuthoringError> {
    if range.start > range.end || range.end > text.len() {
        return Err(AuthoringError::InvalidRange);
    }
    if !text.is_char_boundary(range.start) || !text.is_char_boundary(range.end) {
        return Err(AuthoringError::NotCharBoundary);
    }
    Ok(())
}

/// Replaces nonoverlapping matches inside scope using Find rules (insensitive mode folds accents
/// and expansions like ß to ss); empty query finds nothing.
/// Whole-word checks inspect document neighbors outside scope; replacement text is literal and
/// never re-searched.
pub fn replace_all(
    text: &str,
    scope: Range<usize>,
    query: &str,
    replacement: &str,
    options: MatchOptions,
) -> Result<EditPlan, AuthoringError> {
    check_range(text, &scope)?;
    let mut plan = EditPlan::empty(scope.clone());
    for local in occurrences(&text[scope.clone()], query, options) {
        let range = scope.start + local.start..scope.start + local.end;
        if (!options.whole_word || stands_alone(text, &range))
            && &text[range.clone()] != replacement
        {
            plan.edits.push(Edit {
                range,
                replacement: replacement.to_owned(),
            });
        }
    }
    plan.affected = plan.edits.len();
    Ok(plan)
}

/// Replaces only the supplied current match without advancing or wrapping; a valid range no longer
/// matching query returns an empty plan.
/// Whole-word boundaries use full-document neighbors outside scope.
pub fn replace_current(
    text: &str,
    scope: Range<usize>,
    current: Range<usize>,
    query: &str,
    replacement: &str,
    options: MatchOptions,
) -> Result<EditPlan, AuthoringError> {
    check_range(text, &scope)?;
    check_range(text, &current)?;
    if current.start < scope.start || current.end > scope.end {
        return Err(AuthoringError::CurrentOutsideScope);
    }
    let mut plan = EditPlan::empty(scope);
    let selected = &text[current.clone()];
    let found = occurrences(selected, query, options);
    if found.len() == 1
        && found[0] == (0..selected.len())
        && (!options.whole_word || stands_alone(text, &current))
        && selected != replacement
    {
        plan.edits.push(Edit {
            range: current,
            replacement: replacement.to_owned(),
        });
        plan.affected = 1;
    }
    Ok(plan)
}

/// Find treats scope ends as input bounds; recheck word boundaries against full text.
fn stands_alone(text: &str, range: &Range<usize>) -> bool {
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    !text[..range.start].chars().next_back().is_some_and(is_word)
        && !text[range.end..].chars().next().is_some_and(is_word)
}

/// Expands selection to touched LF-delimited lines; exclusive end at a line start excludes that
/// next line, and empty selection selects only the caret line (including empty EOF line, never
/// whole-doc).
/// CR is treated as ordinary content; the document model normalizes file line endings first.
pub fn complete_line_scope(
    text: &str,
    selection: Range<usize>,
) -> Result<Range<usize>, AuthoringError> {
    check_range(text, &selection)?;
    let start = text[..selection.start].rfind('\n').map_or(0, |at| at + 1);
    let end = if !selection.is_empty() && text.as_bytes()[selection.end - 1] == b'\n' {
        selection.end
    } else {
        text[selection.end..]
            .find('\n')
            .map_or(text.len(), |at| selection.end + at + 1)
    };
    Ok(start..end)
}

fn line_starts(text: &str, scope: Range<usize>) -> impl Iterator<Item = usize> + '_ {
    let start = scope.start;
    let end = scope.end;
    std::iter::once(start).chain(
        text[scope]
            .match_indices('\n')
            .map(move |(at, _)| start + at + 1)
            .take_while(move |at| *at < end),
    )
}

/// Prefixes each touched complete line (including empty lines) with nonempty spaces/tabs,
/// preserving existing bytes and endings.
/// A trailing phantom line after a selected LF is excluded unless it is the explicit empty caret
/// selection.
pub fn indent_lines(
    text: &str,
    selection: Range<usize>,
    prefix: &str,
) -> Result<EditPlan, AuthoringError> {
    let scope = complete_line_scope(text, selection)?;
    if prefix.is_empty() || !prefix.bytes().all(|byte| matches!(byte, b' ' | b'\t')) {
        return Err(AuthoringError::InvalidIndent);
    }
    let mut plan = EditPlan::empty(scope.clone());
    for start in line_starts(text, scope) {
        plan.edits.push(Edit {
            range: start..start,
            replacement: prefix.to_owned(),
        });
    }
    plan.affected = plan.edits.len();
    Ok(plan)
}

/// Removes one leading tab or up to tab_width leading ASCII spaces per line (spaces before a tab
/// are removed while keeping the tab; other whitespace stays).
/// Unindented lines emit no edit; indentation is byte-prefix based, independent of display-column
/// math.
pub fn unindent_lines(
    text: &str,
    selection: Range<usize>,
    tab_width: usize,
) -> Result<EditPlan, AuthoringError> {
    let scope = complete_line_scope(text, selection)?;
    if tab_width == 0 {
        return Err(AuthoringError::InvalidTabWidth);
    }
    let mut plan = EditPlan::empty(scope.clone());
    for start in line_starts(text, scope) {
        let tail = &text.as_bytes()[start..];
        let removed = if tail.first() == Some(&b'\t') {
            1
        } else {
            tail.iter()
                .take(tab_width)
                .take_while(|&&byte| byte == b' ')
                .count()
        };
        if removed > 0 {
            plan.edits.push(Edit {
                range: start..start + removed,
                replacement: String::new(),
            });
        }
    }
    plan.affected = plan.edits.len();
    Ok(plan)
}

/// Takes `token` (and one space after it) away from every touched line when all of them that hold
/// text start with it, and otherwise puts `token` and a space before each at the indentation they
/// share. Blank lines are passed over unless nothing else is touched.
pub fn toggle_line_comment(
    text: &str,
    selections: &[Range<usize>],
    token: &str,
) -> Result<EditPlan, AuthoringError> {
    let mut starts = Vec::new();
    let mut whole: Option<Range<usize>> = None;
    for selection in selections {
        let scope = complete_line_scope(text, selection.clone())?;
        whole = Some(whole.map_or_else(
            || scope.clone(),
            |whole| whole.start.min(scope.start)..whole.end.max(scope.end),
        ));
        starts.extend(line_starts(text, scope));
    }
    starts.sort_unstable();
    starts.dedup();
    let mut plan = EditPlan::empty(whole.unwrap_or(0..0));
    // Each line as where it starts, its own text and how much of that is indentation.
    let mut lines: Vec<(usize, &str, usize)> = starts
        .into_iter()
        .map(|start| {
            let line = text[start..].split('\n').next().unwrap_or("");
            let indent = line.len() - line.trim_start_matches([' ', '\t']).len();
            (start, line, indent)
        })
        .collect();
    if lines.iter().any(|(_, line, _)| !line.trim().is_empty()) {
        lines.retain(|(_, line, _)| !line.trim().is_empty());
    }
    if lines
        .iter()
        .all(|(_, line, indent)| line[*indent..].starts_with(token))
    {
        for (start, line, indent) in lines {
            let at = start + indent;
            let after = &line[indent + token.len()..];
            let end = at + token.len() + usize::from(after.starts_with(' '));
            plan.edits.push(Edit {
                range: at..end,
                replacement: String::new(),
            });
        }
    } else {
        let shared = lines
            .iter()
            .map(|(_, line, indent)| &line[..*indent])
            .reduce(|shared, indent| {
                let same = shared
                    .bytes()
                    .zip(indent.bytes())
                    .take_while(|(a, b)| a == b)
                    .count();
                &shared[..same]
            })
            .map_or(0, str::len);
        for (start, ..) in lines {
            plan.edits.push(Edit {
                range: start + shared..start + shared,
                replacement: format!("{token} "),
            });
        }
    }
    plan.affected = plan.edits.len();
    Ok(plan)
}

/// Sorts touched LF-separated records lexicographically by exact UTF-8 bytes and deduplicates
/// without trimming, locale, or CR normalization (CRLF != LF; empty records participate).
/// Preserves whether the block ended with LF even if an unterminated final record moves, emits one
/// block edit, and sets affected to original record count (or 0 if unchanged).
pub fn sort_unique_lines(text: &str, selection: Range<usize>) -> Result<EditPlan, AuthoringError> {
    let scope = complete_line_scope(text, selection)?;
    let mut plan = EditPlan::empty(scope.clone());
    let block = &text[scope.clone()];
    if block.is_empty() {
        return Ok(plan);
    }
    let trailing_lf = block.ends_with('\n');
    let records = block.strip_suffix('\n').unwrap_or(block);
    let mut lines: Vec<&str> = records.split('\n').collect();
    let input_count = lines.len();
    lines.sort_unstable_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
    lines.dedup();
    let mut replacement = lines.join("\n");
    if trailing_lf {
        replacement.push('\n');
    }
    if replacement != block {
        plan.edits.push(Edit {
            range: scope,
            replacement,
        });
        plan.affected = input_count;
    }
    Ok(plan)
}

pub fn word_count(text: &str, scope: Range<usize>) -> Result<usize, AuthoringError> {
    check_range(text, &scope)?;
    Ok(text[scope].split_whitespace().count())
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXACT: MatchOptions = MatchOptions {
        match_case: true,
        whole_word: false,
    };
    const FOLDED: MatchOptions = MatchOptions {
        match_case: false,
        whole_word: false,
    };
    const WORD: MatchOptions = MatchOptions {
        match_case: true,
        whole_word: true,
    };

    fn applied(text: &str, plan: &EditPlan) -> String {
        let mut previous_end = 0;
        for edit in &plan.edits {
            assert!(edit.range.start >= previous_end);
            assert!(edit.range.start >= plan.scope.start);
            assert!(edit.range.end <= plan.scope.end);
            check_range(text, &edit.range).unwrap();
            previous_end = edit.range.end;
        }
        let mut result = text.to_owned();
        for edit in plan.edits.iter().rev() {
            result.replace_range(edit.range.clone(), &edit.replacement);
        }
        result
    }

    #[test]
    fn replacements_are_literal_original_offsets_and_never_rescan_new_content() {
        let text = "é cat cat 🦀 cat";
        let plan = replace_all(text, 0..text.len(), "cat", "catcat$1\\n", EXACT).unwrap();
        assert_eq!(plan.affected, 3);
        assert_eq!(
            plan.edits
                .iter()
                .map(|e| e.range.clone())
                .collect::<Vec<_>>(),
            [3..6, 7..10, 16..19]
        );
        assert_eq!(
            applied(text, &plan),
            "é catcat$1\\n catcat$1\\n 🦀 catcat$1\\n"
        );
        let plan = replace_all("aaaaa", 0..5, "aa", "a", EXACT).unwrap();
        assert_eq!(plan.affected, 2);
        assert_eq!(applied("aaaaa", &plan), "aaa");
    }

    #[test]
    fn replacement_scope_is_exact_and_whole_words_see_outside_it() {
        let text = "éfoo foo_x (foo) fooé foo";
        let plan = replace_all(text, 0..text.len(), "foo", "X", WORD).unwrap();
        assert_eq!(plan.affected, 2);
        assert_eq!(applied(text, &plan), "éfoo foo_x (X) fooé X");
        assert_eq!(
            replace_all(text, 2..5, "foo", "X", WORD).unwrap().affected,
            0
        );
        assert_eq!(
            replace_all(text, 6..9, "foo", "X", WORD).unwrap().affected,
            0
        );
        let plan = replace_all(text, 2..5, "foo", "X", EXACT).unwrap();
        assert_eq!(plan.scope, 2..5);
        assert_eq!(applied(text, &plan), "éX foo_x (foo) fooé foo");
    }

    #[test]
    fn replacement_uses_the_shared_find_case_and_unicode_rules() {
        let text = "Café Cafe\u{301} café Straße STRASSE";
        let plan = replace_all(text, 0..text.len(), "cafe", "茶", FOLDED).unwrap();
        assert_eq!(plan.affected, 3);
        assert_eq!(applied(text, &plan), "茶 茶 茶 Straße STRASSE");
        let plan = replace_all(text, 0..text.len(), "Café", "K", EXACT).unwrap();
        assert_eq!(plan.affected, 1);
        assert_eq!(applied(text, &plan), "K Cafe\u{301} café Straße STRASSE");
        let plan = replace_all(text, 0..text.len(), "strasse", "road", FOLDED).unwrap();
        assert_eq!(plan.affected, 2);
        assert_eq!(applied(text, &plan), "Café Cafe\u{301} café road road");
    }

    #[test]
    fn current_replacement_verifies_only_the_supplied_match() {
        let text = "猫 cat cat";
        let plan = replace_current(text, 0..text.len(), 8..11, "cat", "猫", EXACT).unwrap();
        assert_eq!(plan.affected, 1);
        assert_eq!(applied(text, &plan), "猫 cat 猫");
        assert_eq!(
            replace_current(text, 0..text.len(), 4..7, "dog", "x", EXACT)
                .unwrap()
                .affected,
            0
        );
        assert_eq!(
            replace_current(text, 0..text.len(), 4..11, "cat", "x", EXACT)
                .unwrap()
                .affected,
            0
        );
        assert_eq!(
            replace_current("catx", 0..4, 0..3, "cat", "x", WORD)
                .unwrap()
                .affected,
            0
        );
        let plan = replace_current("Café", 0..5, 0..5, "cafe", "coffee", FOLDED).unwrap();
        assert_eq!(applied("Café", &plan), "coffee");
        assert_eq!(
            replace_current(text, 0..7, 8..11, "cat", "x", EXACT),
            Err(AuthoringError::CurrentOutsideScope)
        );
    }

    #[test]
    fn empty_missing_and_unchanged_replacements_have_no_edits() {
        for (text, query, replacement) in [
            ("", "x", "y"),
            ("abc", "", "x"),
            ("abc", "z", "x"),
            ("abc", "a", "a"),
        ] {
            let plan = replace_all(text, 0..text.len(), query, replacement, EXACT).unwrap();
            assert_eq!(plan.affected, 0);
            assert!(plan.edits.is_empty());
            assert_eq!(applied(text, &plan), text);
        }
        assert_eq!(
            replace_current("", 0..0, 0..0, "", "x", EXACT)
                .unwrap()
                .affected,
            0
        );
        let plan = replace_all("x x", 0..3, "x", "", EXACT).unwrap();
        assert_eq!(plan.affected, 2);
        assert_eq!(applied("x x", &plan), " ");
        assert_eq!(replace_all("x", 0..0, "x", "y", EXACT).unwrap().affected, 0);
    }

    #[test]
    fn line_scopes_use_half_open_selection_and_explicit_caret_semantics() {
        let text = "α\nbeta\nlast";
        assert_eq!(complete_line_scope(text, 2..3), Ok(0..3));
        assert_eq!(complete_line_scope(text, 2..8), Ok(0..8));
        assert_eq!(complete_line_scope(text, 3..3), Ok(3..8));
        assert_eq!(complete_line_scope(text, 4..8), Ok(3..8));
        assert_eq!(complete_line_scope(text, 8..text.len()), Ok(8..text.len()));
        assert_eq!(complete_line_scope("x\n", 0..2), Ok(0..2));
        assert_eq!(complete_line_scope("x\n", 2..2), Ok(2..2));
        assert_eq!(complete_line_scope("", 0..0), Ok(0..0));
    }

    #[test]
    fn indentation_edits_complete_lines_without_touching_the_next_line() {
        let text = "α\nb\nlast";
        let plan = indent_lines(text, 2..5, "  ").unwrap();
        assert_eq!(plan.scope, 0..5);
        assert_eq!(plan.affected, 2);
        assert_eq!(applied(text, &plan), "  α\n  b\nlast");
        let plan = indent_lines(text, 5..text.len(), "\t").unwrap();
        assert_eq!(plan.affected, 1);
        assert_eq!(applied(text, &plan), "α\nb\n\tlast");
        let plan = indent_lines("x\n", 2..2, "\t").unwrap();
        assert_eq!(applied("x\n", &plan), "x\n\t");
        let plan = indent_lines("", 0..0, "  ").unwrap();
        assert_eq!(plan.affected, 1);
        assert_eq!(applied("", &plan), "  ");
    }

    #[test]
    fn indent_and_unindent_preserve_blank_lines_and_termination() {
        let text = "a\r\n\n最後\r\n";
        let plan = indent_lines(text, 0..text.len(), "\t").unwrap();
        assert_eq!(plan.affected, 3);
        let indented = applied(text, &plan);
        assert_eq!(indented, "\ta\r\n\t\n\t最後\r\n");
        let plan = unindent_lines(&indented, 0..indented.len(), 4).unwrap();
        assert_eq!(plan.affected, 3);
        assert_eq!(applied(&indented, &plan), text);
    }

    #[test]
    fn unindent_removes_only_an_initial_tab_or_the_chosen_number_of_spaces() {
        let text = "\tα\n  b\n     c\n \td\n\u{a0}e\nflat";
        let plan = unindent_lines(text, 0..text.len(), 4).unwrap();
        assert_eq!(plan.affected, 4);
        assert_eq!(applied(text, &plan), "α\nb\n c\n\td\n\u{a0}e\nflat");
        assert_eq!(unindent_lines("", 0..0, 4).unwrap().affected, 0);
        assert_eq!(unindent_lines("a\n", 2..2, 4).unwrap().affected, 0);
        assert_eq!(
            indent_lines("a", 0..1, ""),
            Err(AuthoringError::InvalidIndent)
        );
        assert_eq!(
            indent_lines("a", 0..1, "\n"),
            Err(AuthoringError::InvalidIndent)
        );
        assert_eq!(
            unindent_lines("a", 0..1, 0),
            Err(AuthoringError::InvalidTabWidth)
        );
    }

    #[test]
    fn toggling_a_line_comment_marks_the_shared_indentation_and_takes_it_back() {
        for (text, selections, token, expected) in [
            ("let a;", &[(3, 3)][..], "//", "// let a;"),
            (
                "    a\n\n  b\n",
                &[(0, 10)][..],
                "//",
                "  //   a\n\n  // b\n",
            ),
            // Tabs and spaces share no indentation, so the mark stands at the edge.
            ("\ta\n  b", &[(0, 6)][..], "#", "# \ta\n#   b"),
            // One line without the mark comments them all once more.
            ("# a\nb", &[(0, 5)][..], "#", "# # a\n# b"),
            ("-- a\n  --b\n\nc", &[(0, 10)][..], "--", "a\n  b\n\nc"),
            // Several carets, two of them on one line.
            ("a\nb\nc", &[(4, 4), (0, 0), (5, 5)][..], "#", "# a\nb\n# c"),
            // Only a blank line is touched.
            ("  ", &[(1, 1)][..], "#", "  # "),
            // A selection that ends at a line's start leaves that line.
            ("a\nb", &[(0, 2)][..], "#", "# a\nb"),
        ] {
            let selections: Vec<_> = selections.iter().map(|(from, to)| *from..*to).collect();
            let plan = toggle_line_comment(text, &selections, token).unwrap();
            assert_eq!(applied(text, &plan), expected, "{text:?}");
            assert_eq!(plan.affected, plan.edits.len());
        }
        assert!(toggle_line_comment("a", std::slice::from_ref(&(0..9)), "#").is_err());
    }

    #[test]
    fn sort_unique_uses_exact_bytes_without_trimming_folding_or_normalizing() {
        let text = "é\nz\nA\na\n a\n\na\ne\u{301}\né\n";
        let plan = sort_unique_lines(text, 0..text.len()).unwrap();
        assert_eq!(plan.affected, 9);
        assert_eq!(plan.edits.len(), 1);
        assert_eq!(applied(text, &plan), "\n a\nA\na\ne\u{301}\nz\né\n");
        let mixed = "b\r\nb\na\r\n";
        let plan = sort_unique_lines(mixed, 0..mixed.len()).unwrap();
        assert_eq!(applied(mixed, &plan), "a\r\nb\nb\r\n");
    }

    #[test]
    fn sort_unique_preserves_block_termination_and_record_separation() {
        for (text, expected) in [
            ("b\na\nb", "a\nb"),
            ("b\na\nb\n", "a\nb\n"),
            ("\n\n", "\n"),
            ("b\r\na\r\n", "a\r\nb\r\n"),
        ] {
            let plan = sort_unique_lines(text, 0..text.len()).unwrap();
            assert_eq!(applied(text, &plan), expected);
        }
        for text in ["", "\n", "a", "a\nb\n"] {
            let plan = sort_unique_lines(text, 0..text.len()).unwrap();
            assert_eq!(plan.affected, 0);
            assert!(plan.edits.is_empty());
        }
    }

    #[test]
    fn sort_unique_only_rewrites_the_explicit_complete_line_selection() {
        let text = "before\nc\nb\nb\nafter\n";
        let plan = sort_unique_lines(text, 8..13).unwrap();
        assert_eq!(plan.scope, 7..13);
        assert_eq!(plan.affected, 3);
        assert_eq!(applied(text, &plan), "before\nb\nc\nafter\n");
        let plan = sort_unique_lines(text, 9..9).unwrap();
        assert_eq!(plan.scope, 9..11);
        assert_eq!(
            plan.affected, 0,
            "a caret never implicitly sorts the document"
        );
        let text = "before\nz\na";
        let plan = sort_unique_lines(text, 7..text.len()).unwrap();
        assert_eq!(applied(text, &plan), "before\na\nz");
    }

    #[test]
    fn words_are_nonempty_unicode_whitespace_separated_runs_in_the_exact_scope() {
        let text = " one-two\t猫\n\r\nthree\u{a0}four\u{2003}... ";
        assert_eq!(word_count(text, 0..text.len()), Ok(5));
        let start = text.find('猫').unwrap();
        assert_eq!(word_count(text, start..start + '猫'.len_utf8()), Ok(1));
        assert_eq!(word_count(text, 2..5), Ok(1), "selected fragments count");
        assert_eq!(word_count(text, 0..0), Ok(0));
        assert_eq!(word_count("", 0..0), Ok(0));
        assert_eq!(word_count(" \n\r\t\u{a0}", 0..6), Ok(0));
    }

    #[test]
    fn every_entry_point_rejects_invalid_utf8_or_out_of_bounds_scopes() {
        let text = "é🦀x";
        for range in [1..2, 2..3, 3..6] {
            assert_eq!(
                word_count(text, range.clone()),
                Err(AuthoringError::NotCharBoundary)
            );
            assert_eq!(
                replace_all(text, range.clone(), "x", "y", EXACT),
                Err(AuthoringError::NotCharBoundary)
            );
            assert_eq!(
                replace_current(text, 0..text.len(), range.clone(), "x", "y", EXACT),
                Err(AuthoringError::NotCharBoundary)
            );
            assert_eq!(
                indent_lines(text, range.clone(), " "),
                Err(AuthoringError::NotCharBoundary)
            );
            assert_eq!(
                unindent_lines(text, range.clone(), 4),
                Err(AuthoringError::NotCharBoundary)
            );
            assert_eq!(
                sort_unique_lines(text, range),
                Err(AuthoringError::NotCharBoundary)
            );
        }
        for range in [text.len()..0, 0..text.len() + 1, usize::MAX..usize::MAX] {
            assert_eq!(
                word_count(text, range.clone()),
                Err(AuthoringError::InvalidRange)
            );
            assert_eq!(
                replace_all(text, range.clone(), "", "y", EXACT),
                Err(AuthoringError::InvalidRange)
            );
            assert_eq!(
                replace_current(text, range.clone(), 0..0, "x", "y", EXACT),
                Err(AuthoringError::InvalidRange)
            );
            assert_eq!(
                complete_line_scope(text, range.clone()),
                Err(AuthoringError::InvalidRange)
            );
            assert_eq!(
                indent_lines(text, range.clone(), " "),
                Err(AuthoringError::InvalidRange)
            );
            assert_eq!(
                unindent_lines(text, range.clone(), 4),
                Err(AuthoringError::InvalidRange)
            );
            assert_eq!(
                sort_unique_lines(text, range),
                Err(AuthoringError::InvalidRange)
            );
        }
    }
}
