//! Current-owner reader text over COW terminal rows. No document copy is kept.
use crate::app::{Selection, Spot};
use crate::grid::Line;
use crate::layout::Layout;
use crate::screen::Screen;
use seeddesk_app_window::accessibility::{
    CharacterSelection, TextAnswer, TextChange, TextError, TextQuery, TextQueryKind, TextRectangle,
    TextState, TextUpdate,
};

// Preserve the existing typography observation's stable viewport identity.
pub const CONTROL: &str = "seedterm-appearance";
struct Row {
    number: u64,
    line: Line,
    start: usize,
    count: usize,
    newline: bool,
}
impl Row {
    fn same(&self, other: &Self) -> bool {
        self.number == other.number
            && self.line.shares_payload(&other.line)
            && self.line.revision() == other.line.revision()
            && self.line.columns() == other.line.columns()
            && self.line.retained_columns() == other.line.retained_columns()
            && self.newline == other.newline
    }
    fn scalars(&self) -> impl Iterator<Item = char> + '_ {
        self.line
            .clusters(0, self.line.retained_columns())
            .flat_map(|cluster| cluster.scalars())
            .chain(self.newline.then_some('\n'))
    }
    fn text(&self) -> String {
        self.scalars().collect()
    }
    fn column_offset(&self, column: usize) -> usize {
        self.line
            .clusters(0, self.line.retained_columns())
            .take_while(|cluster| cluster.column + cluster.span <= column)
            .map(|cluster| cluster.scalars().count())
            .sum()
    }
}

#[derive(Default)]
pub struct Document {
    enabled: bool,
    key: Option<(u64, (u64, u64))>,
    revision: u64,
    characters: usize,
    rows: Vec<Row>,
    updates: Vec<TextUpdate>,
    #[cfg(test)]
    range_rows: std::cell::Cell<usize>,
}
impl Document {
    pub fn enable(&mut self, enabled: bool) {
        if self.enabled != enabled {
            self.enabled = enabled;
            self.key = None;
            self.rows.clear();
            self.characters = 0;
            self.updates.clear();
        }
    }
    pub fn reconcile(&mut self, tab: u64, screen: &Screen) {
        if !self.enabled || self.key == Some((tab, screen.identity())) {
            return;
        }
        // The primary buffer's retained history is hidden while an alternate
        // buffer owns the viewport; do not expose that other buffer's text.
        let begin = if screen.modes.alternate {
            screen.maximum_view()
        } else {
            0
        };
        let mut rows = Vec::with_capacity(screen.total_rows() - begin);
        let mut characters = 0usize;
        let first = self.rows.first().map(|row| row.number);
        for index in begin..screen.total_rows() {
            let Some(line) = screen.line(index) else {
                continue;
            };
            let number = screen.number_of(index);
            let newline = index + 1 < screen.total_rows() && !line.wrapped;
            let mut row = Row {
                number,
                line: line.clone(),
                start: characters,
                count: 0,
                newline,
            };
            let old = first
                .and_then(|first| number.checked_sub(first))
                .and_then(|at| usize::try_from(at).ok())
                .and_then(|at| self.rows.get(at));
            row.count = old
                .filter(|old| old.same(&row))
                .map_or_else(|| row.scalars().count(), |old| old.count);
            characters = characters.saturating_add(row.count);
            rows.push(row);
        }
        let mut changes = Vec::new();
        if self.key.is_some()
            && i32::try_from(characters).is_ok()
            && i32::try_from(self.characters).is_ok()
        {
            // Row identities allow eviction at the history limit to be a
            // prefix deletion plus tail insertion, never a full-text replace.
            let (mut old, mut new, mut offset) = (0, 0, 0usize);
            let same_subject = self
                .key
                .is_some_and(|(id, identity)| id == tab && identity.0 == screen.identity().0);
            while old < self.rows.len() || new < rows.len() {
                match (self.rows.get(old), rows.get(new)) {
                    (Some(before), Some(after)) if same_subject && before.same(after) => {
                        offset += after.count;
                        old += 1;
                        new += 1;
                    }
                    (Some(before), Some(after)) if same_subject && before.number < after.number => {
                        changes.push(TextChange::Delete {
                            offset: offset as i32,
                            text: before.text(),
                        });
                        old += 1;
                    }
                    (Some(before), Some(after)) if same_subject && after.number < before.number => {
                        changes.push(TextChange::Insert {
                            offset: offset as i32,
                            text: after.text(),
                        });
                        offset += after.count;
                        new += 1;
                    }
                    (Some(before), Some(after)) => {
                        let before = before.text();
                        let after_text = after.text();
                        if before != after_text || !same_subject {
                            if !before.is_empty() {
                                changes.push(TextChange::Delete {
                                    offset: offset as i32,
                                    text: before,
                                });
                            }
                            if !after_text.is_empty() {
                                changes.push(TextChange::Insert {
                                    offset: offset as i32,
                                    text: after_text,
                                });
                            }
                        }
                        offset += after.count;
                        old += 1;
                        new += 1;
                    }
                    (Some(before), None) => {
                        if before.count > 0 {
                            changes.push(TextChange::Delete {
                                offset: offset as i32,
                                text: before.text(),
                            });
                        }
                        old += 1;
                    }
                    (None, Some(after)) => {
                        if after.count > 0 {
                            changes.push(TextChange::Insert {
                                offset: offset as i32,
                                text: after.text(),
                            });
                        }
                        offset += after.count;
                        new += 1;
                    }
                    (None, None) => break,
                }
            }
        }
        if self.key.is_none()
            || !changes.is_empty()
            || i32::try_from(characters).is_err()
            || i32::try_from(self.characters).is_err()
        {
            let before_revision = self.revision;
            self.revision = self.revision.wrapping_add(1);
            if !changes.is_empty() {
                self.updates.push(TextUpdate {
                    control_id: CONTROL.into(),
                    before_revision,
                    revision: self.revision,
                    changes,
                });
            }
        }
        self.rows = rows;
        self.characters = characters;
        self.key = Some((tab, screen.identity()));
    }
    pub fn drain(&mut self) -> Vec<TextUpdate> {
        std::mem::take(&mut self.updates)
    }
    fn offset(&self, spot: Spot) -> Option<i32> {
        let first = self.rows.first()?.number;
        let row = self
            .rows
            .get(usize::try_from(spot.line.checked_sub(first)?).ok()?)?;
        i32::try_from(row.start + row.column_offset(spot.column)).ok()
    }
    pub fn state(&self, screen: &Screen, selection: Option<Selection>) -> Option<TextState> {
        if !self.enabled || self.key.is_none() {
            return None;
        }
        let cursor = screen.cursor_position();
        let caret = self.offset(Spot {
            line: screen.number_of(cursor.row),
            column: cursor.column,
        });
        let selection = selection.filter(|s| !s.is_empty()).and_then(|s| {
            Some(CharacterSelection {
                anchor: self.offset(s.anchor)?,
                cursor: self.offset(s.head)?,
            })
        });
        Some(TextState {
            revision: self.revision,
            characters: i32::try_from(self.characters).ok()?,
            caret,
            selection,
            editable: false,
        })
    }
    fn range(&self, start: usize, end: usize) -> String {
        let first = self
            .rows
            .partition_point(|row| row.start + row.count <= start);
        let mut result = String::new();
        for row in &self.rows[first..] {
            if row.start >= end {
                break;
            }
            #[cfg(test)]
            self.range_rows.set(self.range_rows.get() + 1);
            result.extend(
                row.scalars().skip(start.saturating_sub(row.start)).take(
                    end.min(row.start + row.count)
                        .saturating_sub(start.max(row.start)),
                ),
            );
        }
        result
    }
    fn boundary_span(
        &self,
        query: &TextQuery,
        offset: usize,
        count: i32,
    ) -> Result<TextAnswer, TextError> {
        let here = self
            .rows
            .partition_point(|row| row.start + row.count <= offset);
        let (mut first, mut last) = (here, here + 1);
        while first > 0 && !self.rows[first - 1].newline {
            first -= 1;
        }
        while last < self.rows.len() && !self.rows[last - 1].newline {
            last += 1;
        }
        loop {
            let start = self.rows[first].start;
            let end = self.rows[last - 1].start + self.rows[last - 1].count;
            // Only this explicit boundary query materializes context. Retained
            // COW rows remain the owner; no second document is kept per edit.
            let text = self.range(start, end);
            let (span, before, after) =
                query.boundary_in_window(self.revision, count, start as i32, &text)?;
            if !before && !after {
                return Ok(TextAnswer::Span {
                    text: self.range(span.start as usize, span.end as usize),
                    start: span.start,
                    end: span.end,
                });
            }
            let previous = (first, last);
            // Geometric growth bounds repeated copying while expanding to hard newlines (shared
            // Unicode barriers; soft wraps are not), so huge logical paragraphs or blank runs
            // require correspondingly large temporary windows.
            let growth = last - first;
            if before {
                first = first.saturating_sub(growth);
                while first > 0 && !self.rows[first - 1].newline {
                    first -= 1;
                }
            }
            if after {
                last = last.saturating_add(growth).min(self.rows.len());
                while last < self.rows.len() && !self.rows[last - 1].newline {
                    last += 1;
                }
            }
            if previous == (first, last) {
                return Err(TextError::Unavailable);
            }
        }
    }
    fn character(&self, offset: usize) -> Option<char> {
        let row = self.rows.get(
            self.rows
                .partition_point(|row| row.start + row.count <= offset),
        )?;
        row.scalars().nth(offset.checked_sub(row.start)?)
    }
    pub fn spot(&self, offset: i32) -> Option<Spot> {
        let offset = usize::try_from(offset).ok()?;
        if offset > self.characters {
            return None;
        }
        if offset == self.characters {
            let row = self.rows.last()?;
            return (row.line.retained_columns() <= row.line.columns()).then_some(Spot {
                line: row.number,
                column: row.line.retained_columns(),
            });
        }
        let row = self.rows.get(
            self.rows
                .partition_point(|row| row.start + row.count <= offset),
        )?;
        let mut at = row.start;
        for cluster in row.line.clusters(0, row.line.retained_columns()) {
            if at == offset {
                return (cluster.column <= row.line.columns()).then_some(Spot {
                    line: row.number,
                    column: cluster.column,
                });
            }
            at += cluster.scalars().count();
            if offset < at {
                return None;
            } // a scalar inside one displayed cluster
        }
        (at == offset && row.line.retained_columns() <= row.line.columns()).then_some(Spot {
            line: row.number,
            column: row.line.retained_columns(),
        })
    }
    fn rectangle(
        &self,
        offset: usize,
        screen: &Screen,
        layout: &Layout,
        scale: i32,
    ) -> Option<TextRectangle> {
        let row = self.rows.get(
            self.rows
                .partition_point(|row| row.start + row.count <= offset),
        )?;
        let visible = visible_row(row, screen)?;
        let mut at = row.start;
        for cluster in row.line.clusters(0, row.line.retained_columns()) {
            let end = at + cluster.scalars().count();
            if offset < end {
                return cluster_rectangle(row, visible, &cluster, layout, scale);
            }
            at = end;
        }
        None
    }

    /// Union of Self::rectangle across start..end, returning None if any character lacks one; walks
    /// each touched row once rather than per character.
    fn range_rectangle(
        &self,
        start: usize,
        end: usize,
        screen: &Screen,
        layout: &Layout,
        scale: i32,
    ) -> Option<TextRectangle> {
        let first = self
            .rows
            .partition_point(|row| row.start + row.count <= start);
        let mut extent: Option<TextRectangle> = None;
        let mut offset = start;
        for row in &self.rows[first..] {
            if offset >= end {
                break;
            }
            let visible = visible_row(row, screen)?;
            let mut at = row.start;
            for cluster in row.line.clusters(0, row.line.retained_columns()) {
                if offset >= end {
                    break;
                }
                let next = at + cluster.scalars().count();
                if offset < next {
                    let rect = cluster_rectangle(row, visible, &cluster, layout, scale)?;
                    extent = Some(extent.map_or(rect, |old| union(old, rect)));
                    offset = next;
                }
                at = next;
            }
            // What is left of this row is its line break, which has no
            // rectangle of its own.
            if offset < end.min(row.start + row.count) {
                return None;
            }
        }
        if offset < end {
            return None;
        }
        extent
    }
    pub fn answer(
        &self,
        query: &TextQuery,
        screen: &Screen,
        layout: &Layout,
        scale: i32,
    ) -> Result<TextAnswer, TextError> {
        if !self.enabled || self.key.is_none() {
            return Err(TextError::Unavailable);
        }
        if query.revision != self.revision {
            return Err(TextError::Stale);
        }
        let count = i32::try_from(self.characters).map_err(|_| TextError::Unavailable)?;
        let range = |start: i32, end: i32| {
            let end = if end == -1 { count } else { end };
            if start < 0 || end < start || end > count {
                return Err(TextError::Invalid);
            }
            Ok((start as usize, end as usize))
        };
        match query.kind {
            TextQueryKind::Range { start, end } => {
                let (start, end) = range(start, end)?;
                Ok(TextAnswer::Text(self.range(start, end)))
            }
            TextQueryKind::Character { offset } => {
                if !(0..count).contains(&offset) {
                    return Err(TextError::Invalid);
                }
                self.character(offset as usize)
                    .map(TextAnswer::Character)
                    .ok_or(TextError::Invalid)
            }
            TextQueryKind::StringAtOffset {
                offset,
                granularity,
                legacy,
            } => {
                if !(0..=count).contains(&offset)
                    || (!legacy && granularity > 4)
                    || (legacy && granularity > 6)
                {
                    return Err(TextError::Invalid);
                }
                if offset < count && granularity != 0 {
                    return self.boundary_span(query, offset as usize, count);
                }
                let start = offset as usize;
                let end = start + usize::from(offset < count);
                Ok(TextAnswer::Span {
                    text: self.range(start, end),
                    start: start as i32,
                    end: end as i32,
                })
            }
            TextQueryKind::CharacterExtents { offset } => {
                if !(0..count).contains(&offset) {
                    return Err(TextError::Invalid);
                }
                Ok(TextAnswer::Rectangle(self.rectangle(
                    offset as usize,
                    screen,
                    layout,
                    scale,
                )))
            }
            TextQueryKind::RangeExtents { start, end } => {
                let (start, end) = range(start, end)?;
                if start == end {
                    return Ok(TextAnswer::Rectangle(None));
                }
                Ok(TextAnswer::Rectangle(
                    self.range_rectangle(start, end, screen, layout, scale),
                ))
            }
            TextQueryKind::OffsetAtPoint { x, y } => {
                let (x, y) = (
                    f64::from(x) * f64::from(scale.max(1)),
                    f64::from(y) * f64::from(scale.max(1)),
                );
                if !layout.grid.holds(x, y) {
                    return Ok(TextAnswer::Offset(None));
                }
                let (row, column) = layout.cell_at(x, y);
                let offset = self.offset(Spot {
                    line: screen.number_of(screen.first_visible_row() + row),
                    column,
                });
                Ok(TextAnswer::Offset(offset.filter(|offset| {
                    self.rectangle(*offset as usize, screen, layout, scale)
                        .is_some()
                })))
            }
        }
    }
}

fn visible_row(row: &Row, screen: &Screen) -> Option<usize> {
    let index = screen.row_of(row.number)?;
    let visible = index.checked_sub(screen.first_visible_row())?;
    (visible < screen.rows).then_some(visible)
}

/// Where `cluster` of `row` is drawn, in the reader's units, or nothing for
/// one cropped by a narrowed window.
fn cluster_rectangle(
    row: &Row,
    visible: usize,
    cluster: &crate::grid::Cluster<'_>,
    layout: &Layout,
    scale: i32,
) -> Option<TextRectangle> {
    if cluster.column + cluster.span > row.line.columns() {
        return None;
    }
    let rect = layout.cell_box(visible, cluster.column, cluster.span);
    let scale = scale.max(1);
    Some(TextRectangle {
        x: rect.x / scale,
        y: rect.y / scale,
        width: (rect.width + scale - 1) / scale,
        height: (rect.height + scale - 1) / scale,
    })
}

fn union(old: TextRectangle, rect: TextRectangle) -> TextRectangle {
    let x = old.x.min(rect.x);
    let y = old.y.min(rect.y);
    TextRectangle {
        x,
        y,
        width: (old.x + old.width).max(rect.x + rect.width) - x,
        height: (old.y + old.height).max(rect.y + rect.height) - y,
    }
}

#[cfg(test)]
#[path = "terminal_text_tests.rs"]
mod tests;
