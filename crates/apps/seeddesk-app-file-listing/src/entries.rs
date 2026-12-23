//! A folder's entries as many models of it hold them at once. A search adds
//! a few dozen rows at a time and a link's facts change one, so the entries
//! lie in blocks that models share: a change copies the block it falls in and
//! no other, however large the folder is.

use std::io;
use std::sync::Arc;

use crate::files::Entry;

/// How many entries one block holds: what the smallest change copies.
const BLOCK: usize = 256;

#[derive(Clone, Default)]
pub(crate) struct Entries {
    /// Every block but the last is full.
    blocks: Vec<Arc<Vec<Entry>>>,
    len: usize,
}

impl Entries {
    pub(crate) fn new(entries: Vec<Entry>) -> io::Result<Self> {
        let mut held = Self::default();
        held.extend(entries)?;
        Ok(held)
    }

    pub(crate) const fn len(&self) -> usize {
        self.len
    }

    pub(crate) fn get(&self, index: usize) -> Option<&Entry> {
        self.blocks.get(index / BLOCK)?.get(index % BLOCK)
    }

    pub(crate) fn first(&self) -> Option<&Entry> {
        self.get(0)
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &Entry> {
        self.blocks.iter().flat_map(|block| block.iter())
    }

    /// Add `entries` behind the others, which other models go on sharing.
    pub(crate) fn extend(&mut self, entries: Vec<Entry>) -> io::Result<()> {
        let mut entries = entries.into_iter();
        if !self.len.is_multiple_of(BLOCK) {
            if let Some(last) = self.blocks.last_mut() {
                let room = BLOCK - last.len();
                let last = Arc::make_mut(last);
                last.try_reserve(room.min(entries.len()))
                    .map_err(io::Error::other)?;
                let before = last.len();
                last.extend(entries.by_ref().take(room));
                self.len += last.len() - before;
            }
        }
        self.blocks
            .try_reserve(entries.len().div_ceil(BLOCK))
            .map_err(io::Error::other)?;
        while entries.len() > 0 {
            let mut block = Vec::new();
            block
                .try_reserve_exact(entries.len().min(BLOCK))
                .map_err(io::Error::other)?;
            block.extend(entries.by_ref().take(BLOCK));
            self.len += block.len();
            self.blocks.push(Arc::new(block));
        }
        Ok(())
    }

    /// Put `entry` in the place of the one at `index`, and answer that one.
    pub(crate) fn replace(&mut self, index: usize, entry: Entry) -> Entry {
        let block = Arc::make_mut(&mut self.blocks[index / BLOCK]);
        std::mem::replace(&mut block[index % BLOCK], entry)
    }

    /// Where the entry lies that `compare` finds equal, in entries that are
    /// in its order.
    pub(crate) fn binary_search_by(
        &self,
        mut compare: impl FnMut(&Entry) -> std::cmp::Ordering,
    ) -> Option<usize> {
        let block = self
            .blocks
            .partition_point(|block| block.last().is_some_and(|last| compare(last).is_lt()));
        let found = self.blocks.get(block)?.binary_search_by(compare).ok()?;
        Some(block * BLOCK + found)
    }

    #[cfg(test)]
    pub(crate) fn shared_blocks(&self, other: &Self) -> usize {
        self.blocks
            .iter()
            .zip(&other.blocks)
            .filter(|(one, other)| Arc::ptr_eq(one, other))
            .count()
    }
}

impl std::ops::Index<usize> for Entries {
    type Output = Entry;

    fn index(&self, index: usize) -> &Entry {
        &self.blocks[index / BLOCK][index % BLOCK]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::{Facts, Kind};

    fn entry(index: usize) -> Entry {
        let name = format!("{index:06}");
        Entry {
            path: format!("/folder/{name}").into(),
            name,
            kind: Kind::File,
            link: false,
            executable: false,
            size: index as u64,
            total: None,
            modified: None,
            preview_revision: None,
            facts: Facts::Known,
        }
    }

    fn entries(range: std::ops::Range<usize>) -> Vec<Entry> {
        range.map(entry).collect()
    }

    #[test]
    fn entries_are_found_where_a_plain_list_would_hold_them() {
        for count in [0, 1, BLOCK - 1, BLOCK, BLOCK + 1, 3 * BLOCK + 7] {
            let plain = entries(0..count);
            let held = Entries::new(plain.clone()).unwrap();
            assert_eq!(held.len(), count);
            assert!(held.iter().eq(plain.iter()));
            assert_eq!(held.first(), plain.first());
            assert_eq!(held.get(count), None);
            for (index, entry) in plain.iter().enumerate() {
                assert_eq!(&held[index], entry);
                let found = held.binary_search_by(|other| other.path.cmp(&entry.path));
                assert_eq!(found, Some(index));
            }
            assert_eq!(
                held.binary_search_by(|other| other.path.as_path().cmp("/folder/none".as_ref())),
                None
            );
        }
    }

    #[test]
    fn adding_a_few_copies_at_most_the_last_block() {
        let mut held = Entries::new(entries(0..10 * BLOCK + 5)).unwrap();
        let before = held.clone();
        held.extend(entries(10 * BLOCK + 5..11 * BLOCK + 5))
            .unwrap();
        assert!(held.iter().eq(entries(0..11 * BLOCK + 5).iter()));
        assert_eq!(held.shared_blocks(&before), 10);
        assert_eq!(
            before.len(),
            10 * BLOCK + 5,
            "the older model keeps its own"
        );
        let full = Entries::new(entries(0..BLOCK)).unwrap();
        let mut longer = full.clone();
        longer.extend(entries(BLOCK..BLOCK + 1)).unwrap();
        assert_eq!(longer.shared_blocks(&full), 1);
        assert_eq!(longer.len(), BLOCK + 1);
    }

    #[test]
    fn replacing_one_copies_its_block_alone() {
        let before = Entries::new(entries(0..4 * BLOCK)).unwrap();
        let mut held = before.clone();
        let old = held.replace(BLOCK + 3, entry(999_999));
        assert_eq!(old, entry(BLOCK + 3));
        assert_eq!(held[BLOCK + 3], entry(999_999));
        assert_eq!(before[BLOCK + 3], old);
        assert_eq!(held.shared_blocks(&before), 3);
    }
}
