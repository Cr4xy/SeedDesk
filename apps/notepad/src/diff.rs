//! Two-level Myers diff (lines, then intra-line words) for the side-by-side view when a file
//! changes on disk.
//! Aligns deletions beside replacements in shared rows so both sides scroll together with
//! word-level change highlights.

use std::ops::Range;

/// Max edit distance before treating the remaining region as one changed block, bounding O(N*D)
/// Myers work so unrelated files do not freeze the window.
const LINE_DIFFERENCES: usize = 2000;

/// The most work, in steps along the texts, one comparison may do.
const LINE_WORK: usize = 40_000_000;

const WORD_DIFFERENCES: usize = 200;
const WORD_WORK: usize = 400_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DiffRow {
    pub left: Option<usize>,
    pub right: Option<usize>,
    /// Whether the two sides differ on this row. A row with only one side
    /// always does.
    pub changed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Same,
    Out,
    In,
}

/// The shortest edit script between `a` and `b`, or nothing when finding it
/// would take more than `differences` changes or `work` steps.
fn shortest_edit<T: PartialEq>(
    a: &[T],
    b: &[T],
    differences: usize,
    work: usize,
) -> Option<Vec<Step>> {
    let (n, m) = (a.len(), b.len());
    if n == 0 && m == 0 {
        return Some(Vec::new());
    }
    let most = (n + m).min(differences);
    let offset = most + 1;
    let mut v = vec![0_usize; 2 * most + 3];
    // Each round's furthest-reaching points, kept only as wide as that round
    // reached, for walking the path back afterwards.
    let mut trace: Vec<Vec<usize>> = Vec::new();
    let mut spent = 0_usize;
    for d in 0..=most {
        let from = offset - d;
        trace.push(v[from.saturating_sub(1)..=(offset + d + 1).min(v.len() - 1)].to_vec());
        let mut k = -(d as isize);
        while k <= d as isize {
            let index = (offset as isize + k) as usize;
            let down = k == -(d as isize) || (k != d as isize && v[index - 1] < v[index + 1]);
            let mut x = if down { v[index + 1] } else { v[index - 1] + 1 };
            let mut y = (x as isize - k) as usize;
            while x < n && y < m && a[x] == b[y] {
                x += 1;
                y += 1;
                spent += 1;
            }
            v[index] = x;
            spent += 1;
            if spent > work {
                return None;
            }
            if x >= n && y >= m {
                return Some(walk_back(&trace, offset, n, m, d));
            }
            k += 2;
        }
    }
    None
}

fn walk_back(trace: &[Vec<usize>], offset: usize, n: usize, m: usize, last: usize) -> Vec<Step> {
    let mut steps = Vec::with_capacity(n + m);
    let (mut x, mut y) = (n, m);
    for d in (1..=last).rev() {
        let recorded = &trace[d];
        // The recorded slice starts one before `offset - d`.
        let base = offset - d - 1;
        let at = |k: isize| recorded[(offset as isize + k) as usize - base];
        let k = x as isize - y as isize;
        let down = k == -(d as isize) || (k != d as isize && at(k - 1) < at(k + 1));
        let previous_k = if down { k + 1 } else { k - 1 };
        let previous_x = at(previous_k);
        let previous_y = (previous_x as isize - previous_k) as usize;
        while x > previous_x && y > previous_y {
            steps.push(Step::Same);
            x -= 1;
            y -= 1;
        }
        steps.push(if down { Step::In } else { Step::Out });
        x = previous_x;
        y = previous_y;
    }
    while x > 0 && y > 0 {
        steps.push(Step::Same);
        x -= 1;
        y -= 1;
    }
    steps.reverse();
    steps
}

pub fn align(left: &[&str], right: &[&str]) -> Vec<DiffRow> {
    let prefix = left.iter().zip(right).take_while(|(a, b)| a == b).count();
    let suffix = left[prefix..]
        .iter()
        .rev()
        .zip(right[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let (left_middle, right_middle) = (
        &left[prefix..left.len() - suffix],
        &right[prefix..right.len() - suffix],
    );

    let mut rows = Vec::with_capacity(left.len().max(right.len()) + 8);
    for index in 0..prefix {
        rows.push(DiffRow {
            left: Some(index),
            right: Some(index),
            changed: false,
        });
    }
    let steps = shortest_edit(left_middle, right_middle, LINE_DIFFERENCES, LINE_WORK)
        .unwrap_or_else(|| {
            let mut steps = vec![Step::Out; left_middle.len()];
            steps.extend(std::iter::repeat_n(Step::In, right_middle.len()));
            steps
        });
    let (mut a, mut b) = (prefix, prefix);
    let mut out: Vec<usize> = Vec::new();
    let mut came: Vec<usize> = Vec::new();
    let flush = |rows: &mut Vec<DiffRow>, out: &mut Vec<usize>, came: &mut Vec<usize>| {
        for index in 0..out.len().max(came.len()) {
            rows.push(DiffRow {
                left: out.get(index).copied(),
                right: came.get(index).copied(),
                changed: true,
            });
        }
        out.clear();
        came.clear();
    };
    for step in steps {
        match step {
            Step::Same => {
                flush(&mut rows, &mut out, &mut came);
                rows.push(DiffRow {
                    left: Some(a),
                    right: Some(b),
                    changed: false,
                });
                a += 1;
                b += 1;
            }
            Step::Out => {
                out.push(a);
                a += 1;
            }
            Step::In => {
                came.push(b);
                b += 1;
            }
        }
    }
    flush(&mut rows, &mut out, &mut came);
    for index in 0..suffix {
        rows.push(DiffRow {
            left: Some(a + index),
            right: Some(b + index),
            changed: false,
        });
    }
    rows
}

/// The runs of neighbouring rows the two sides differ on, from the top: the changes a reader steps
/// through.
pub fn changes(rows: &[DiffRow]) -> Vec<Range<usize>> {
    let mut found: Vec<Range<usize>> = Vec::new();
    for (index, _) in rows.iter().enumerate().filter(|(_, row)| row.changed) {
        match found.last_mut() {
            Some(last) if last.end == index => last.end = index + 1,
            _ => found.push(index..index + 1),
        }
    }
    found
}

/// Which of `changes` follows the one `row` stands in or after, or comes before it, coming round
/// at either end.
pub fn step(changes: &[Range<usize>], row: usize, later: bool) -> Option<usize> {
    let last = changes.len().checked_sub(1)?;
    Some(if later {
        let next = changes.partition_point(|change| change.start <= row);
        if next > last {
            0
        } else {
            next
        }
    } else {
        changes
            .partition_point(|change| change.end <= row)
            .checked_sub(1)
            .unwrap_or(last)
    })
}

/// The line one side shows on row `at`, or on the nearest row to it where that side has one; the
/// row below wins over one as far above.
pub fn nearest_line(
    rows: &[DiffRow],
    at: usize,
    side: impl Fn(&DiffRow) -> Option<usize>,
) -> Option<usize> {
    let at = at.min(rows.len());
    let below = rows[at..]
        .iter()
        .enumerate()
        .find_map(|(away, row)| Some((away, side(row)?)));
    let above = rows[..at]
        .iter()
        .rev()
        .enumerate()
        .find_map(|(away, row)| Some((away + 1, side(row)?)));
    [below, above]
        .into_iter()
        .flatten()
        .min_by_key(|(away, _)| *away)
        .map(|(_, line)| line)
}

/// How many lines went out of the left side and came in on the right.
pub fn tally(rows: &[DiffRow]) -> (usize, usize) {
    rows.iter()
        .filter(|row| row.changed)
        .fold((0, 0), |(out, came), row| {
            (
                out + usize::from(row.left.is_some()),
                came + usize::from(row.right.is_some()),
            )
        })
}

/// The pieces a line is compared in: runs of letters and digits, runs of
/// blank space, and every other character on its own.
fn words(line: &str) -> Vec<Range<usize>> {
    #[derive(PartialEq)]
    enum Kind {
        Word,
        Space,
        Other,
    }
    let kind = |character: char| {
        if character.is_alphanumeric() || character == '_' {
            Kind::Word
        } else if character.is_whitespace() {
            Kind::Space
        } else {
            Kind::Other
        }
    };
    let mut pieces: Vec<Range<usize>> = Vec::new();
    let mut previous: Option<Kind> = None;
    for (offset, character) in line.char_indices() {
        let current = kind(character);
        let joins = current != Kind::Other && previous.as_ref() == Some(&current);
        match pieces.last_mut() {
            Some(last) if joins => last.end = offset + character.len_utf8(),
            _ => pieces.push(offset..offset + character.len_utf8()),
        }
        previous = Some(current);
    }
    pieces
}

/// The parts of two lines standing beside each other that differ: the byte
/// ranges of the left line that went out and of the right line that came in.
/// Neighbouring ranges are joined, so a changed phrase is marked as one.
pub fn changed_parts(left: &str, right: &str) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
    let whole = || {
        (
            (!left.is_empty())
                .then_some(0..left.len())
                .into_iter()
                .collect(),
            (!right.is_empty())
                .then_some(0..right.len())
                .into_iter()
                .collect(),
        )
    };
    if left.len() > crate::view::MARKED_LINE_BYTES || right.len() > crate::view::MARKED_LINE_BYTES {
        return whole();
    }
    let left_words = words(left);
    let right_words = words(right);
    let left_text: Vec<&str> = left_words
        .iter()
        .map(|range| &left[range.clone()])
        .collect();
    let right_text: Vec<&str> = right_words
        .iter()
        .map(|range| &right[range.clone()])
        .collect();
    let Some(steps) = shortest_edit(&left_text, &right_text, WORD_DIFFERENCES, WORD_WORK) else {
        return whole();
    };
    let (mut out, mut came) = (Vec::new(), Vec::new());
    let (mut a, mut b) = (0, 0);
    let join = |ranges: &mut Vec<Range<usize>>, range: Range<usize>| match ranges.last_mut() {
        Some(last) if last.end == range.start => last.end = range.end,
        _ => ranges.push(range),
    };
    for step in steps {
        match step {
            Step::Same => {
                a += 1;
                b += 1;
            }
            Step::Out => {
                join(&mut out, left_words[a].clone());
                a += 1;
            }
            Step::In => {
                join(&mut came, right_words[b].clone());
                b += 1;
            }
        }
    }
    (out, came)
}

#[cfg(test)]
mod tests {
    use super::{
        align, changed_parts, changes, nearest_line, shortest_edit, step, tally, DiffRow, Step,
    };

    fn row(left: Option<usize>, right: Option<usize>, changed: bool) -> DiffRow {
        DiffRow {
            left,
            right,
            changed,
        }
    }

    #[test]
    fn identical_texts_are_one_unchanged_row_per_line() {
        let lines = ["a", "b", "c"];
        let rows = align(&lines, &lines);
        assert_eq!(rows.len(), 3);
        assert!(rows.iter().all(|row| !row.changed));
        assert_eq!(tally(&rows), (0, 0));
    }

    #[test]
    fn a_line_that_came_in_stands_beside_nothing() {
        let rows = align(&["a", "c"], &["a", "b", "c"]);
        assert_eq!(
            rows,
            vec![
                row(Some(0), Some(0), false),
                row(None, Some(1), true),
                row(Some(1), Some(2), false),
            ]
        );
        assert_eq!(tally(&rows), (0, 1));
    }

    #[test]
    fn a_replaced_line_stands_beside_its_replacement() {
        let rows = align(&["a", "old", "c", "gone"], &["a", "new", "c"]);
        assert_eq!(
            rows,
            vec![
                row(Some(0), Some(0), false),
                row(Some(1), Some(1), true),
                row(Some(2), Some(2), false),
                row(Some(3), None, true),
            ]
        );
        assert_eq!(tally(&rows), (2, 1));
    }

    #[test]
    fn changes_are_stepped_through_from_any_row_and_come_round() {
        assert!(changes(&[]).is_empty());
        assert_eq!(step(&[], 0, true), None);
        let rows = align(
            &["a", "old", "gone", "b", "c", "d", "last"],
            &["a", "new", "b", "c", "came", "d"],
        );
        let found = changes(&rows);
        assert_eq!(found, vec![1..3, 5..6, 7..8]);
        for (row, next, previous) in [
            (0, 0, 2),
            (1, 1, 2),
            (2, 1, 2),
            (3, 1, 0),
            (5, 2, 0),
            (6, 2, 1),
            (7, 0, 1),
        ] {
            assert_eq!(step(&found, row, true), Some(next), "after row {row}");
            assert_eq!(step(&found, row, false), Some(previous), "before row {row}");
        }
    }

    #[test]
    fn a_row_one_side_left_empty_has_the_nearest_line_of_that_side() {
        let left = |row: &DiffRow| row.left;
        let right = |row: &DiffRow| row.right;
        let gone = align(&["a", "x", "y", "b"], &["a", "b"]);
        assert_eq!(nearest_line(&gone, 1, left), Some(1));
        assert_eq!(nearest_line(&gone, 1, right), Some(0), "the line above");
        assert_eq!(nearest_line(&gone, 2, right), Some(1), "the line below");
        let one = align(&["a", "b"], &["a", "x", "b"]);
        assert_eq!(nearest_line(&one, 1, left), Some(1), "as near, so below");
        let top = align(&["x", "y", "b"], &["b"]);
        assert_eq!(
            nearest_line(&top, 0, right),
            Some(0),
            "nothing stands above"
        );
        assert_eq!(nearest_line(&[], 0, left), None);
    }

    #[test]
    fn every_line_of_both_sides_is_on_exactly_one_row_in_order() {
        let left: Vec<String> = (0..60).map(|i| format!("{}", i * 7 % 13)).collect();
        let right: Vec<String> = (0..55).map(|i| format!("{}", i * 5 % 11)).collect();
        let left: Vec<&str> = left.iter().map(String::as_str).collect();
        let right: Vec<&str> = right.iter().map(String::as_str).collect();
        let rows = align(&left, &right);
        let lefts: Vec<usize> = rows.iter().filter_map(|row| row.left).collect();
        let rights: Vec<usize> = rows.iter().filter_map(|row| row.right).collect();
        assert_eq!(lefts, (0..60).collect::<Vec<_>>());
        assert_eq!(rights, (0..55).collect::<Vec<_>>());
        for row in &rows {
            if let (Some(a), Some(b), false) = (row.left, row.right, row.changed) {
                assert_eq!(left[a], right[b], "an unchanged row holds the same line");
            }
        }
    }

    #[test]
    fn the_edit_found_is_the_shortest_one() {
        let steps = shortest_edit(
            &["a", "b", "c", "a", "b", "b", "a"],
            &["c", "b", "a", "b", "a", "c"],
            100,
            10_000,
        )
        .expect("small texts compare");
        let changes = steps.iter().filter(|step| **step != Step::Same).count();
        assert_eq!(changes, 5, "Myers' own example needs five changes");
    }

    #[test]
    fn texts_too_different_to_compare_in_time_are_one_changed_block() {
        let left: Vec<String> = (0..3000).map(|i| format!("left {i}")).collect();
        let right: Vec<String> = (0..3000).map(|i| format!("right {i}")).collect();
        let left: Vec<&str> = left.iter().map(String::as_str).collect();
        let right: Vec<&str> = right.iter().map(String::as_str).collect();
        let rows = align(&left, &right);
        assert_eq!(rows.len(), 3000);
        assert!(rows.iter().all(|row| row.changed));
        assert_eq!(tally(&rows), (3000, 3000));
    }

    #[test]
    fn inside_a_changed_line_only_the_words_that_differ_are_marked() {
        let (out, came) = changed_parts("let answer = 41;", "let answer = 42;");
        assert_eq!(out, vec![13..15]);
        assert_eq!(came, vec![13..15]);
        let (out, came) = changed_parts("one two", "one big two");
        assert!(out.is_empty());
        assert_eq!(came, vec![4..8], "the word and the space it brought");
    }
}
