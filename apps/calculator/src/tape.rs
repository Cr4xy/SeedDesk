//! Persistent append-only 32-way radix tree with a tail buffer: closing windows snapshot the
//! session for the recovery writer in O(1) while the user continues typing, copying only the
//! root-to-leaf path on later appends.

use std::sync::Arc;

const BITS: u32 = 5;
const WIDTH: usize = 1 << BITS;
const MASK: usize = WIDTH - 1;

enum Node<T> {
    Branch(Vec<Arc<Node<T>>>),
    Leaf(Vec<Arc<T>>),
}

pub struct Tape<T> {
    len: usize,
    /// How far the root's children are shifted: [`BITS`] for a root over
    /// leaves.
    shift: u32,
    root: Arc<Node<T>>,
    /// The newest entries, up to a whole leaf of them.
    tail: Arc<Vec<Arc<T>>>,
}

impl<T> Clone for Tape<T> {
    fn clone(&self) -> Self {
        Self {
            len: self.len,
            shift: self.shift,
            root: Arc::clone(&self.root),
            tail: Arc::clone(&self.tail),
        }
    }
}

impl<T> Default for Tape<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: std::fmt::Debug> std::fmt::Debug for Tape<T> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_list().entries(self.iter()).finish()
    }
}

impl<T: PartialEq> PartialEq for Tape<T> {
    fn eq(&self, other: &Self) -> bool {
        self.len == other.len && self.iter().eq(other.iter())
    }
}

impl<T> Tape<T> {
    pub fn new() -> Self {
        Self {
            len: 0,
            shift: BITS,
            root: Arc::new(Node::Branch(Vec::new())),
            tail: Arc::new(Vec::new()),
        }
    }

    pub const fn len(&self) -> usize {
        self.len
    }

    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    const fn tail_offset(&self) -> usize {
        if self.len < WIDTH {
            0
        } else {
            ((self.len - 1) >> BITS) << BITS
        }
    }

    pub fn get(&self, index: usize) -> Option<&T> {
        if index >= self.len {
            return None;
        }
        let offset = self.tail_offset();
        if index >= offset {
            return self.tail.get(index - offset).map(|entry| &**entry);
        }
        let mut node = &*self.root;
        let mut level = self.shift;
        loop {
            match node {
                Node::Branch(children) => {
                    node = children.get((index >> level) & MASK)?;
                    level = level.saturating_sub(BITS);
                }
                Node::Leaf(entries) => return entries.get(index & MASK).map(|entry| &**entry),
            }
        }
    }

    #[cfg(test)]
    pub fn first(&self) -> Option<&T> {
        self.get(0)
    }

    #[cfg(test)]
    pub fn last(&self) -> Option<&T> {
        self.len.checked_sub(1).and_then(|index| self.get(index))
    }

    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &T> + ExactSizeIterator + '_ {
        (0..self.len).map(|index| &self[index])
    }

    /// Add `entry` at the end. Copies at most one path of nodes, and only
    /// those another copy of the list still shares.
    pub fn push(&mut self, entry: T) {
        if self.len - self.tail_offset() < WIDTH {
            Arc::make_mut(&mut self.tail).push(Arc::new(entry));
            self.len += 1;
            return;
        }
        let full = std::mem::replace(&mut self.tail, Arc::new(vec![Arc::new(entry)]));
        let leaf = Arc::new(Node::Leaf(
            Arc::try_unwrap(full).unwrap_or_else(|shared| (*shared).clone()),
        ));
        if (self.len >> BITS) > (1 << self.shift) {
            let path = new_path(self.shift, leaf);
            self.root = Arc::new(Node::Branch(vec![Arc::clone(&self.root), path]));
            self.shift += BITS;
        } else {
            self.root = push_leaf(self.len, self.shift, &self.root, leaf);
        }
        self.len += 1;
    }
}

impl<T> std::ops::Index<usize> for Tape<T> {
    type Output = T;
    fn index(&self, index: usize) -> &T {
        self.get(index).expect("an entry of the list")
    }
}

fn new_path<T>(level: u32, leaf: Arc<Node<T>>) -> Arc<Node<T>> {
    let mut node = leaf;
    let mut at = 0;
    while at < level {
        node = Arc::new(Node::Branch(vec![node]));
        at += BITS;
    }
    node
}

/// `parent`, at `level`, with `leaf` placed after the first `len - 1`
/// entries the tree holds: a copy of the path down to it, sharing the rest.
fn push_leaf<T>(len: usize, level: u32, parent: &Arc<Node<T>>, leaf: Arc<Node<T>>) -> Arc<Node<T>> {
    let Node::Branch(children) = &**parent else {
        unreachable!("a leaf is never above another leaf");
    };
    let mut children = children.clone();
    let index = ((len - 1) >> level) & MASK;
    let placed = if level == BITS {
        leaf
    } else if let Some(child) = children.get(index) {
        push_leaf(len, level - BITS, child, leaf)
    } else {
        new_path(level - BITS, leaf)
    };
    if index < children.len() {
        children[index] = placed;
    } else {
        children.push(placed);
    }
    Arc::new(Node::Branch(children))
}

#[cfg(test)]
mod tests {
    use super::{Tape, WIDTH};

    #[test]
    fn every_entry_is_where_it_was_put_at_every_length() {
        let mut tape = Tape::new();
        for count in 0..(WIDTH * WIDTH * 3 + 7) {
            assert_eq!(tape.len(), count);
            tape.push(count);
            if count % 97 == 0 || count < 70 {
                assert!((0..=count).all(|index| tape[index] == index), "{count}");
            }
        }
        assert!(tape.iter().copied().eq(0..tape.len()));
        assert_eq!(tape.get(tape.len()), None);
    }

    #[test]
    fn a_copy_keeps_what_it_held_while_the_list_grows() {
        let mut tape = Tape::new();
        for entry in 0..5_000 {
            tape.push(entry);
        }
        let copy = tape.clone();
        for entry in 5_000..6_000 {
            tape.push(entry);
        }
        assert_eq!(copy.len(), 5_000);
        assert!(copy.iter().copied().eq(0..5_000));
        assert!(tape.iter().copied().eq(0..6_000));
    }

    #[test]
    fn growing_after_a_copy_shares_every_entry_and_copies_one_path() {
        use std::sync::Arc;
        let mut tape = Tape::new();
        for entry in 0..(WIDTH * WIDTH * 2) {
            tape.push(Arc::new(entry));
        }
        let copy = tape.clone();
        tape.push(Arc::new(usize::MAX));
        assert!(copy
            .iter()
            .zip(tape.iter())
            .all(|(kept, now)| Arc::ptr_eq(kept, now)));
        // The root is shared below the copied path: only the newest leaves
        // differ between the two.
        let super::Node::Branch(before) = &*copy.root else {
            unreachable!()
        };
        let super::Node::Branch(after) = &*tape.root else {
            unreachable!()
        };
        let shared = before
            .iter()
            .zip(after)
            .filter(|(a, b)| Arc::ptr_eq(a, b))
            .count();
        assert!(shared + 1 >= before.len(), "{shared} of {}", before.len());
    }
}
