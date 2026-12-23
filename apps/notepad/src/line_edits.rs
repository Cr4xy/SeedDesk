//! Everyday line and several-caret commands of a [`Document`]. Every change is one undo step
//! over all carets, built from the text as it stood and applied in one pass.

use std::ops::Range;

use super::{class_of, display_column, Class, Cursor, Document, Splice};

/// What asking for the next occurrence did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Occurrence {
    /// Each bare caret now selects the word it stands at.
    Word,
    /// One more occurrence of the selected text is selected.
    Added,
    /// Every occurrence is selected already.
    NoMore,
    /// No word stands at the caret.
    Nothing,
}

impl Document {
    /// The first and last line a cursor touches. A selection that ends at the very start of a
    /// line holds nothing of that line.
    fn touched_lines(&self, cursor: &Cursor) -> (usize, usize) {
        let range = cursor.range();
        let first = self.position_of(range.start).line;
        let end = self.position_of(range.end);
        let last = if end.byte == 0 && end.line > first {
            end.line - 1
        } else {
            end.line
        };
        (first, last)
    }

    /// Apply ascending, separate edits measured in the text as it stands, as one undo step that
    /// leaves the carets at `after`.
    fn apply_lines(&mut self, edits: Vec<(Range<usize>, String)>, after: Vec<Cursor>) {
        let before = self.cursors();
        let splices = edits
            .iter()
            .rev()
            .map(|(range, inserted)| Splice {
                at: range.start,
                removed: self.text[range.clone()].to_owned(),
                inserted: inserted.clone(),
            })
            .collect();
        let edits: Vec<(Range<usize>, &str)> = edits
            .iter()
            .map(|(range, text)| (range.clone(), text.as_str()))
            .collect();
        self.splice_batch(&edits);
        self.record(splices, before, after, None, true);
    }

    /// Put a copy of every selection just after it, and a copy of a bare caret's line below that
    /// line. The carets and selections move to the copies.
    pub fn duplicate_lines(&mut self) {
        struct Copy {
            at: usize,
            /// The line this copies, or nothing when it copies a selection.
            line: Option<usize>,
            text: String,
            /// The cursors that go with the copy, as their place in `cursors`.
            moved: Vec<usize>,
        }
        let cursors = self.cursors();
        let mut copies: Vec<Copy> = Vec::with_capacity(cursors.len());
        for (index, cursor) in cursors.iter().enumerate() {
            let copy = match cursor.selection() {
                Some(range) => Copy {
                    at: range.end,
                    line: None,
                    text: self.text[range].to_owned(),
                    moved: vec![index],
                },
                None => {
                    let line = self.position_of(cursor.caret).line;
                    if let Some(copy) = copies.iter_mut().find(|copy| copy.line == Some(line)) {
                        copy.moved.push(index);
                        continue;
                    }
                    Copy {
                        at: self.line_end(line),
                        line: Some(line),
                        text: format!("\n{}", self.line(line)),
                        moved: vec![index],
                    }
                }
            };
            copies.push(copy);
        }
        // A selection that ends where its line does is copied before that line is.
        copies.sort_by_key(|copy| (copy.at, copy.line.is_some()));
        let mut after = cursors.clone();
        let mut edits: Vec<(Range<usize>, String)> = Vec::with_capacity(copies.len());
        let mut added = 0;
        for copy in copies {
            let start = copy.at + added;
            for index in copy.moved {
                let cursor = &cursors[index];
                let place = |offset: usize| match copy.line {
                    Some(line) => start + 1 + (offset - self.line_start(line)),
                    None => start + (offset - cursor.range().start),
                };
                after[index] = Cursor {
                    caret: place(cursor.caret),
                    anchor: place(cursor.anchor),
                    goal: None,
                };
            }
            added += copy.text.len();
            match edits.last_mut() {
                Some((range, text)) if range.start == copy.at => text.push_str(&copy.text),
                _ => edits.push((copy.at..copy.at, copy.text)),
            }
        }
        self.apply_lines(edits, after);
    }

    /// Delete every line a caret or a selection touches, leaving one caret for each run of them
    /// on the line that takes its place, at the column it was in. Answers whether anything went.
    pub fn delete_lines(&mut self) -> bool {
        if self.text.is_empty() {
            return false;
        }
        let mut blocks: Vec<(usize, usize, Cursor, bool)> = self
            .cursors()
            .into_iter()
            .enumerate()
            .map(|(index, cursor)| {
                let (first, last) = self.touched_lines(&cursor);
                (first, last, cursor, index == 0)
            })
            .collect();
        blocks.sort_by_key(|(first, last, ..)| (*first, *last));
        let mut merged: Vec<(usize, usize, Cursor, bool)> = Vec::with_capacity(blocks.len());
        for (first, last, cursor, primary) in blocks {
            match merged.last_mut() {
                Some(block) if first <= block.1 + 1 => {
                    block.1 = block.1.max(last);
                    if primary {
                        (block.2, block.3) = (cursor, true);
                    }
                }
                _ => merged.push((first, last, cursor, primary)),
            }
        }
        let mut edits = Vec::with_capacity(merged.len());
        let mut after = Vec::with_capacity(merged.len());
        let mut gone = 0;
        for (first, last, cursor, primary) in merged {
            let position = self.position_of(cursor.caret);
            let column = display_column(self.line(position.line), position.byte);
            let (range, caret) = if last + 1 < self.line_count() {
                let next = self.offset_at_column(last + 1, column);
                let range = self.line_start(first)..self.line_start(last + 1);
                (range.clone(), next - range.len())
            } else if first > 0 {
                // The last line goes with the break before it.
                let previous = self.offset_at_column(first - 1, column);
                (self.line_end(first - 1)..self.text.len(), previous)
            } else {
                (0..self.text.len(), 0)
            };
            let caret = Cursor::at(caret - gone);
            if primary {
                after.insert(0, caret);
            } else {
                after.push(caret);
            }
            gone += range.len();
            edits.push((range, String::new()));
        }
        self.apply_lines(edits, after);
        true
    }

    /// The word a caret stands in or directly after, or the run of symbols there.
    fn word_near(&self, offset: usize) -> Option<Range<usize>> {
        let position = self.position_of(offset);
        let line = self.line(position.line);
        let is_word = |character: Option<char>| {
            character.is_some_and(|character| class_of(character) == Class::Word)
        };
        let range = if !is_word(line[position.byte..].chars().next())
            && is_word(line[..position.byte].chars().next_back())
        {
            self.word_at(self.previous_boundary(offset))
        } else {
            self.word_at(offset)
        };
        (!self.text[range.clone()].trim().is_empty()).then_some(range)
    }

    /// Select the word at each bare caret, or, once the primary caret has a selection, the next
    /// place its text stands that no caret has selected, coming round at the end of the text.
    /// That place becomes the primary one, so asking again goes on from it.
    pub fn select_next_occurrence(&mut self) -> Occurrence {
        let mut cursors = self.cursors();
        let Some(selected) = cursors[0].selection() else {
            let Some(word) = self.word_near(cursors[0].caret) else {
                return Occurrence::Nothing;
            };
            let select = |range: Range<usize>| Cursor {
                caret: range.end,
                anchor: range.start,
                goal: None,
            };
            cursors[0] = select(word);
            for cursor in &mut cursors[1..] {
                if cursor.selection().is_none() {
                    if let Some(word) = self.word_near(cursor.caret) {
                        *cursor = select(word);
                    }
                }
            }
            self.set_cursors(cursors);
            return Occurrence::Word;
        };
        let needle = &self.text[selected.clone()];
        let taken = self.selections();
        let free = |found: &Range<usize>| {
            let next = taken.partition_point(|range| range.end <= found.start);
            taken.get(next).is_none_or(|range| range.start >= found.end)
        };
        let find = |mut from: usize| {
            while let Some(at) = self.text[from..].find(needle) {
                let found = from + at..from + at + needle.len();
                if free(&found) {
                    return Some(found);
                }
                from = found.start + needle.chars().next().map_or(1, char::len_utf8);
            }
            None
        };
        let Some(found) = find(selected.end).or_else(|| find(0)) else {
            return Occurrence::NoMore;
        };
        cursors.insert(
            0,
            Cursor {
                caret: found.end,
                anchor: found.start,
                goal: None,
            },
        );
        self.set_cursors(cursors);
        Occurrence::Added
    }

    /// Put one more caret on the line above the topmost caret, or below the bottommost one, at
    /// the column that caret keeps. Answers whether there was such a line.
    pub fn add_caret_vertically(&mut self, down: bool) -> bool {
        let mut cursors = self.cursors();
        // A selection reaches out to its own end there, wherever its caret stands.
        let outer = |cursor: &Cursor| {
            let range = cursor.range();
            let edge = if down { range.end } else { range.start };
            if cursor.caret == edge {
                *cursor
            } else {
                Cursor::at(edge)
            }
        };
        let outermost = if down {
            cursors.iter().map(outer).max_by_key(|cursor| cursor.caret)
        } else {
            cursors.iter().map(outer).min_by_key(|cursor| cursor.caret)
        };
        let Some(outermost) = outermost else {
            return false;
        };
        let line = self.position_of(outermost.caret).line;
        if (down && line + 1 >= self.line_count()) || (!down && line == 0) {
            return false;
        }
        let added = self.moved_vertically(outermost, if down { 1 } else { -1 }, false);
        cursors.insert(0, added);
        self.set_cursors(cursors);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Cursor, Document, LineEnding};
    use super::Occurrence;

    fn document(text: &str, cursors: &[(usize, usize)]) -> Document {
        let mut document = Document::new(text, LineEnding::Lf);
        document.set_cursors(
            cursors
                .iter()
                .map(|(anchor, caret)| Cursor::selecting(*anchor, *caret))
                .collect(),
        );
        document
    }

    fn places(document: &Document) -> Vec<(usize, usize)> {
        document
            .cursors()
            .iter()
            .map(|cursor| (cursor.anchor, cursor.caret))
            .collect()
    }

    /// One undo brings back both the text and the carets, and one redo the change.
    #[track_caller]
    fn one_step(mut document: Document, before: &str, cursors: &[(usize, usize)]) {
        let (after, moved) = (document.text().to_owned(), places(&document));
        assert!(document.undo());
        assert_eq!(document.text(), before);
        assert_eq!(places(&document), cursors);
        assert!(!document.can_undo());
        assert!(document.redo());
        assert_eq!(document.text(), after);
        assert_eq!(places(&document), moved);
    }

    #[test]
    fn duplicating_copies_lines_below_and_selections_after_themselves() {
        for (text, cursors, expected, moved) in [
            ("one\ntwo", vec![(1, 1)], "one\none\ntwo", vec![(5, 5)]),
            ("one\ntwo", vec![(7, 7)], "one\ntwo\ntwo", vec![(11, 11)]),
            ("", vec![(0, 0)], "\n", vec![(1, 1)]),
            // Two carets on one line copy it once and stay apart.
            (
                "ab\nc",
                vec![(0, 0), (2, 2)],
                "ab\nab\nc",
                vec![(3, 3), (5, 5)],
            ),
            (
                "a\nb\nc",
                vec![(4, 4), (0, 0)],
                "a\na\nb\nc\nc",
                vec![(8, 8), (2, 2)],
            ),
            ("one two", vec![(0, 3)], "oneone two", vec![(3, 6)]),
            // A selection made backwards stays backwards.
            ("äö", vec![(4, 2)], "äöö", vec![(6, 4)]),
            // A selection up to a line's end and a caret there copy in that order.
            (
                "ab\ncd",
                vec![(0, 2), (2, 2)],
                "abab\nab\ncd",
                vec![(2, 4), (7, 7)],
            ),
        ] {
            let mut document = document(text, &cursors);
            document.duplicate_lines();
            assert_eq!(document.text(), expected, "{text:?} {cursors:?}");
            assert_eq!(places(&document), moved, "{text:?} {cursors:?}");
            one_step(document, text, &cursors);
        }
    }

    #[test]
    fn deleting_takes_every_touched_line_and_keeps_the_column() {
        for (text, cursors, expected, moved) in [
            ("one\ntwo\nthree", vec![(5, 5)], "one\nthree", vec![(5, 5)]),
            // The last line goes with the break before it.
            ("one\ntwo", vec![(6, 6)], "one", vec![(2, 2)]),
            ("one\n", vec![(4, 4)], "one", vec![(0, 0)]),
            ("only", vec![(2, 2)], "", vec![(0, 0)]),
            // A selection that ends at a line's start leaves that line.
            ("a\nb\nc", vec![(0, 2)], "b\nc", vec![(0, 0)]),
            ("a\nb\nc", vec![(0, 3)], "c", vec![(1, 1)]),
            (
                "a\nb\nc\nd\ne",
                vec![(6, 6), (0, 0)],
                "b\nc\ne",
                vec![(4, 4), (0, 0)],
            ),
            ("a\nb\nc", vec![(0, 0), (2, 2)], "c", vec![(0, 0)]),
        ] {
            let mut document = document(text, &cursors);
            assert!(document.delete_lines());
            assert_eq!(document.text(), expected, "{text:?} {cursors:?}");
            assert_eq!(places(&document), moved, "{text:?} {cursors:?}");
            one_step(document, text, &cursors);
        }
        let mut empty = document("", &[(0, 0)]);
        assert!(!empty.delete_lines());
        assert!(!empty.can_undo());
    }

    #[test]
    fn the_next_occurrence_starts_with_the_word_and_comes_round() {
        let mut document = document("cat dog cat\ncat", &[(9, 9)]);
        assert_eq!(document.select_next_occurrence(), Occurrence::Word);
        assert_eq!(places(&document), [(8, 11)]);
        assert_eq!(document.select_next_occurrence(), Occurrence::Added);
        assert_eq!(places(&document)[0], (12, 15));
        assert_eq!(document.select_next_occurrence(), Occurrence::Added);
        assert_eq!(places(&document)[0], (0, 3), "it came round");
        assert_eq!(document.select_next_occurrence(), Occurrence::NoMore);
        assert_eq!(document.cursor_count(), 3);
        document.insert("ox");
        assert_eq!(document.text(), "ox dog ox\nox");
    }

    #[test]
    fn a_caret_just_after_a_word_selects_it_and_blanks_select_nothing() {
        let mut after = document("ab cd", &[(2, 2)]);
        assert_eq!(after.select_next_occurrence(), Occurrence::Word);
        assert_eq!(after.selected_text(), Some("ab"));
        let mut blank = document("a   b", &[(2, 2)]);
        assert_eq!(blank.select_next_occurrence(), Occurrence::Nothing);
        assert_eq!(places(&blank), [(2, 2)]);
        // Places that overlap a selection are passed over.
        let mut overlapping = document("ééé", &[(0, 4)]);
        assert_eq!(overlapping.select_next_occurrence(), Occurrence::NoMore);
    }

    #[test]
    fn carets_are_added_outwards_at_the_column_the_outermost_one_keeps() {
        let text = "abcdef\nab\n\tabcdef";
        let mut document = document(text, &[(5, 5)]);
        assert!(!document.add_caret_vertically(false));
        assert!(document.add_caret_vertically(true));
        assert_eq!(
            places(&document),
            [(9, 9), (5, 5)],
            "a short line ends early"
        );
        assert!(document.add_caret_vertically(true));
        // Column five is one past the tab's four columns.
        assert_eq!(places(&document)[0], (12, 12));
        assert!(!document.add_caret_vertically(true));
        document.place_caret(12, false);
        assert!(document.add_caret_vertically(false));
        assert!(document.add_caret_vertically(false));
        assert_eq!(places(&document)[0], (5, 5));
        assert_eq!(document.cursor_count(), 3);
    }

    #[test]
    fn a_caret_is_added_outside_a_selection_over_several_lines() {
        for (selection, down, added) in [
            ((3, 7), false, 0),
            ((7, 3), false, 0),
            ((3, 7), true, 10),
            ((7, 3), true, 10),
        ] {
            let mut document = document("ab\ncd\nef\ngh", &[selection]);
            assert!(document.add_caret_vertically(down));
            assert_eq!(places(&document), [(added, added), selection]);
        }
    }
}
