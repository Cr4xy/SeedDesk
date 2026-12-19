//! Tracks cumulative selection intent over an immutable row window so replacement worker requests
//! carry the full desired result; point overrides and added ranges stay bounded to loaded anchors
//! or cached focus.
//! Page installation must acknowledge this revision before rebasing the domain.

use crate::listing_model::{Handle, SelectionChange, Window};
use std::sync::atomic::{AtomicU64, Ordering};
static NEXT: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SelectionAck {
    pub token: u64,
    pub revision: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Interval {
    pub first: u64,
    pub last: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Base {
    Published,
    None,
    All,
    Range(Interval),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesiredSelection {
    pub(crate) origin: Handle,
    token: u64,
    pub(crate) base: Base,
    pub(crate) added: Vec<Interval>,
    pub(crate) flipped: Vec<u64>,
    pub(crate) cursor: Option<u64>,
    pub(crate) anchor: Option<u64>,
    pub(crate) revision: u64,
    count: u64,
    first: u64,
    end: u64,
    committed_focus: Option<u64>,
    range_anchor: Option<u64>,
    initial_anchor: Option<u64>,
    absolute_anchor: Option<u64>,
}

/// The target is still navigation, not an observed identity to toggle/open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PendingRow {
    pub index: u64,
}

impl DesiredSelection {
    pub fn new(window: &Window) -> Self {
        Self {
            origin: window.model.clone(),
            token: NEXT
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
                .expect("selection token exhausted"),
            base: Base::Published,
            added: Vec::new(),
            flipped: Vec::new(),
            cursor: window.cursor.as_ref().map(|(index, _)| *index),
            anchor: window.anchor,
            revision: 0,
            count: window.summary.count,
            first: window.start,
            end: window.start.saturating_add(window.rows.len() as u64),
            committed_focus: window.cursor.as_ref().map(|(index, _)| *index),
            initial_anchor: window.anchor,
            absolute_anchor: None,
            range_anchor: window
                .anchor
                .or_else(|| window.cursor.as_ref().map(|(index, _)| *index)),
        }
    }

    pub fn acknowledged(&self, window: &Window) -> bool {
        window.selection_ack == Some(self.ack())
    }
    pub(crate) const fn ack(&self) -> SelectionAck {
        SelectionAck {
            token: self.token,
            revision: self.revision,
        }
    }
    pub const fn revision(&self) -> u64 {
        self.revision
    }
    pub const fn cursor(&self) -> Option<u64> {
        self.cursor
    }
    pub const fn anchor(&self) -> Option<u64> {
        self.anchor
    }
    pub fn origin(&self) -> &Handle {
        &self.origin
    }
    pub fn pending(&self) -> bool {
        self.revision != 0
    }

    pub fn observed(&self, index: u64) -> bool {
        (self.first..self.end).contains(&index) || self.committed_focus == Some(index)
    }

    /// Reject only an unobserved dependent target. The owner shows its pending
    /// navigation honestly and does not retarget Space/activation to another row.
    pub fn change(&mut self, change: SelectionChange) -> Result<(), PendingRow> {
        match change {
            SelectionChange::Only(index) => {
                self.absolute(Base::Range(Interval {
                    first: index,
                    last: index,
                }));
                self.cursor = Some(index);
                self.anchor = Some(index);
                self.range_anchor = Some(index);
                self.absolute_anchor = Some(index);
            }
            SelectionChange::Clear => {
                self.absolute(Base::None);
                self.cursor = None;
                self.anchor = None;
                self.range_anchor = None;
                self.absolute_anchor = None;
            }
            SelectionChange::All => {
                self.absolute(Base::All);
                self.cursor = self.cursor.or_else(|| (self.count != 0).then_some(0));
                self.anchor = self.cursor;
                self.range_anchor = self.cursor;
                self.absolute_anchor = self.cursor;
            }
            SelectionChange::Cursor(index) => {
                self.cursor = Some(index);
                self.anchor = Some(index);
                self.range_anchor = Some(index);
            }
            SelectionChange::Toggle(index) => {
                if !self.observed(index) {
                    return Err(PendingRow { index });
                }
                match self.flipped.binary_search(&index) {
                    Ok(position) => {
                        self.flipped.remove(position);
                    }
                    Err(position) => self.flipped.insert(position, index),
                }
                self.cursor = Some(index);
                self.anchor = Some(index);
                self.range_anchor = Some(index);
            }
            SelectionChange::Range { target, additive } => {
                let anchor = self.range_anchor.unwrap_or(target);
                if additive
                    && !self.observed(anchor)
                    && self.initial_anchor != Some(anchor)
                    && self.absolute_anchor != Some(anchor)
                {
                    return Err(PendingRow { index: anchor });
                }
                self.range_anchor = Some(anchor);
                let range = Interval {
                    first: anchor.min(target),
                    last: anchor.max(target),
                };
                if additive {
                    // Union forces true, so prior parity in this range is gone.
                    self.flipped
                        .retain(|index| *index < range.first || *index > range.last);
                    self.added.push(range);
                    self.added.sort_by_key(|range| range.first);
                    let mut write = 0;
                    for read in 0..self.added.len() {
                        let next = self.added[read];
                        if write != 0 && next.first <= self.added[write - 1].last.saturating_add(1)
                        {
                            self.added[write - 1].last = self.added[write - 1].last.max(next.last);
                        } else {
                            self.added[write] = next;
                            write += 1;
                        }
                    }
                    self.added.truncate(write);
                } else {
                    self.absolute(Base::Range(range));
                    self.absolute_anchor = Some(anchor);
                }
                self.cursor = Some(target);
                self.anchor = Some(anchor);
            }
        }
        self.revision = self
            .revision
            .checked_add(1)
            .expect("selection intent revision exhausted");
        Ok(())
    }

    fn absolute(&mut self, base: Base) {
        self.base = base;
        self.added.clear();
        self.flipped.clear();
    }

    /// Project only a loaded row's flag; directory-wide aggregates stay with
    /// the last acknowledged worker result until this revision is prepared.
    pub fn selected(&self, index: u64, published: bool) -> bool {
        let base = match self.base {
            Base::Published => published,
            Base::None => false,
            Base::All => true,
            Base::Range(range) => (range.first..=range.last).contains(&index),
        };
        let added = self
            .added
            .iter()
            .any(|range| (range.first..=range.last).contains(&index));
        (base || added) != self.flipped.binary_search(&index).is_ok()
    }

    /// Content-free counters for the endpoint/domain memory invariant.
    pub fn retained_items(&self) -> (usize, usize, u64) {
        (
            self.added.len(),
            self.flipped.len(),
            self.end - self.first + u64::from(self.committed_focus.is_some()),
        )
    }
}
