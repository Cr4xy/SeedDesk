//! Shared lists of protocol objects, keyed by object id.

use indexmap::IndexMap;
use wayland_server::backend::ObjectId;

/// Protocol objects that every client of a seat or an output shares, such as
/// its `wl_pointer`, `wl_keyboard` or `wl_output` resources.
///
/// SeedDesk patch: these lists were vectors scanned in full whenever one of
/// their objects was destroyed. A disconnecting client has all of its objects
/// destroyed in one dispatch, so a client holding N of them cost about N²/2
/// comparisons on the compositor's main loop, enough to stall it past the
/// session watchdog. Removal by id here empties the object's slot in constant
/// time; once the emptied slots outnumber the objects left, one pass moves
/// those objects into a map sized to them, so a teardown costs a bounded
/// number of passes and no operation costs the size the list once had.
/// Iteration keeps insertion order, which some callers rely on to pick a
/// client's first object.
#[derive(Clone, Debug)]
pub(crate) struct ObjectMap<V> {
    entries: IndexMap<ObjectId, Option<V>>,
    vacant: usize,
}

impl<V> Default for ObjectMap<V> {
    fn default() -> Self {
        Self {
            entries: IndexMap::new(),
            vacant: 0,
        }
    }
}

impl<V> ObjectMap<V> {
    pub(crate) fn insert(&mut self, id: ObjectId, value: V) {
        if let Some(None) = self.entries.insert(id, Some(value)) {
            self.vacant -= 1;
        }
    }

    pub(crate) fn remove(&mut self, id: &ObjectId) -> Option<V> {
        #[cfg(test)]
        test_counters::count_removal();
        let value = self.entries.get_mut(id)?.take()?;
        self.vacant += 1;
        if self.vacant > self.entries.len() / 2 {
            self.compact();
        }
        Some(value)
    }

    /// Move the objects left into a map sized to them, in insertion order.
    ///
    /// Compacting in place would keep the hash table at the largest size the
    /// list ever reached, and rebuilding it clears every control byte of that
    /// capacity: after one burst of thousands of objects, each later small
    /// compaction would cost the old peak. The old table is freed without
    /// being cleared.
    fn compact(&mut self) {
        let slots = self.entries.len();
        let mut live = IndexMap::with_capacity(slots - self.vacant);
        live.extend(
            std::mem::take(&mut self.entries)
                .into_iter()
                .filter(|(_, value)| value.is_some()),
        );
        // The slots walked, and the capacity initialised for the survivors.
        #[cfg(test)]
        test_counters::count_visits(slots + live.capacity());
        self.entries = live;
        self.vacant = 0;
    }

    pub(crate) fn get(&self, id: &ObjectId) -> Option<&V> {
        self.entries.get(id)?.as_ref()
    }

    pub(crate) fn get_mut(&mut self, id: &ObjectId) -> Option<&mut V> {
        self.entries.get_mut(id)?.as_mut()
    }

    pub(crate) fn contains(&self, id: &ObjectId) -> bool {
        self.get(id).is_some()
    }

    /// The slot at `index` in insertion order: `None` past the end, and
    /// `Some(None)` for a slot whose object was removed.
    pub(crate) fn slot(&self, index: usize) -> Option<Option<&V>> {
        let (_, value) = self.entries.get_index(index)?;
        #[cfg(test)]
        test_counters::count_visits(1);
        Some(value.as_ref())
    }

    /// Remove every object, yielding them in insertion order.
    ///
    /// The map is taken whole rather than drained in place, which would clear
    /// every control byte of its hash table, however few objects it holds.
    pub(crate) fn drain(&mut self) -> impl Iterator<Item = V> + '_ {
        self.vacant = 0;
        std::mem::take(&mut self.entries)
            .into_iter()
            .filter_map(|(_, value)| value)
    }

    // A named iterator type, unlike an opaque one, is known to hold no
    // destructor, so its borrow ends with its last use.
    #[allow(clippy::type_complexity)]
    pub(crate) fn values(
        &self,
    ) -> std::iter::FilterMap<indexmap::map::Values<'_, ObjectId, Option<V>>, fn(&Option<V>) -> Option<&V>> {
        fn present<V>(value: &Option<V>) -> Option<&V> {
            #[cfg(test)]
            test_counters::count_visits(1);
            value.as_ref()
        }
        self.entries.values().filter_map(present as fn(&Option<V>) -> Option<&V>)
    }

    pub(crate) fn values_mut(&mut self) -> impl Iterator<Item = &mut V> + '_ {
        self.entries.values_mut().filter_map(|value| {
            #[cfg(test)]
            test_counters::count_visits(1);
            value.as_mut()
        })
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.entries.len() == self.vacant
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len() - self.vacant
    }

    /// Slots held, including emptied ones not yet dropped.
    #[cfg(test)]
    pub(crate) fn slots(&self) -> usize {
        self.entries.len()
    }
}

/// Counts of keyed removals and of entries visited on the current thread,
/// across every [`ObjectMap`] and subsurface child list. Tests compare them
/// with the number of objects torn down: a destroy path that scans a shared
/// list shows up as visits growing with the square of that number. A
/// compaction also counts the capacity it initialises, so a list whose cost
/// follows the size it once had shows up too. Counting is deterministic,
/// unlike timing.
#[cfg(test)]
pub(crate) mod test_counters {
    use std::cell::Cell;

    thread_local! {
        static REMOVALS: Cell<usize> = const { Cell::new(0) };
        static VISITS: Cell<usize> = const { Cell::new(0) };
    }

    pub(crate) fn count_removal() {
        REMOVALS.with(|count| count.set(count.get() + 1));
    }

    pub(crate) fn count_visits(visits: usize) {
        VISITS.with(|count| count.set(count.get() + visits));
    }

    /// Reset both counts on this thread.
    pub(crate) fn reset() {
        REMOVALS.with(|count| count.set(0));
        VISITS.with(|count| count.set(0));
    }

    /// Keyed removals and visited entries since the last [`reset`].
    pub(crate) fn read() -> (usize, usize) {
        (REMOVALS.with(Cell::get), VISITS.with(Cell::get))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wayland::test_support::{Fixture, State};
    use wayland_server::{protocol::wl_callback::WlCallback, Resource};

    #[test]
    fn removal_keeps_insertion_order_and_drops_emptied_slots_in_bounded_passes() {
        let f = Fixture::new();
        let ids = (0..64)
            .map(|_| {
                f.client
                    .create_resource::<WlCallback, _, State>(&f.handle(), 1, ())
                    .unwrap()
                    .id()
            })
            .collect::<Vec<_>>();
        let mut map = ObjectMap::default();
        for (value, id) in ids.iter().enumerate() {
            map.insert(id.clone(), value);
        }
        test_counters::reset();
        // Remove every value but multiples of three, front to back.
        for (value, id) in ids.iter().enumerate() {
            if value % 3 != 0 {
                assert_eq!(map.remove(id), Some(value));
                assert!(map.slots() <= 2 * map.len() + 1);
            }
        }
        let (removals, visits) = test_counters::read();
        assert_eq!(removals, 42);
        assert!(visits < 2 * ids.len(), "{visits} visits");
        assert_eq!(map.remove(&ids[1]), None);
        assert_eq!(
            map.values().copied().collect::<Vec<_>>(),
            (0..64).filter(|value| value % 3 == 0).collect::<Vec<_>>()
        );
        assert!(map.contains(&ids[3]) && !map.contains(&ids[4]));
    }

    #[test]
    fn churn_after_a_large_burst_costs_only_the_live_objects() {
        const PEAK: usize = 4096;
        const CYCLES: usize = 1000;
        const BATCH: usize = 3;
        let f = Fixture::new();
        let ids = (0..PEAK)
            .map(|_| {
                f.client
                    .create_resource::<WlCallback, _, State>(&f.handle(), 1, ())
                    .unwrap()
                    .id()
            })
            .collect::<Vec<_>>();
        let mut map = ObjectMap::default();
        for (value, id) in ids.iter().enumerate() {
            map.insert(id.clone(), value);
        }
        for (value, id) in ids.iter().enumerate() {
            assert_eq!(map.remove(id), Some(value));
        }
        assert_eq!(map.slots(), 0);

        // Short lifetimes after the burst: each cycle creates a few objects,
        // checks their order and destroys them, the middle one first.
        test_counters::reset();
        for cycle in 0..CYCLES {
            let batch = (0..BATCH).map(|k| (cycle * BATCH + k) % PEAK).collect::<Vec<_>>();
            for &value in &batch {
                map.insert(ids[value].clone(), value);
            }
            assert_eq!(map.values().copied().collect::<Vec<_>>(), batch);
            for &value in [batch[1], batch[0], batch[2]].iter() {
                assert_eq!(map.remove(&ids[value]), Some(value));
            }
            assert_eq!(map.len(), 0);
        }
        // A constant per object: a compaction that touched the burst's
        // capacity would add thousands of visits to every cycle.
        let (removals, visits) = test_counters::read();
        assert_eq!(removals, CYCLES * BATCH);
        assert!(visits <= 4 * removals, "{removals} removals visited {visits} entries");
    }
}
