//! The union of sources actually admitted to native delivery. Raw requests and
//! accepted XKB holds do not enter this ledger until a caller admits delivery.
//! Route policy, source limits and physical intent remain the caller's.
use std::collections::{btree_map::Entry, BTreeMap, BTreeSet};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Press {
    First,
    Shared,
    Duplicate,
    RouteChanged,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Release<Route> {
    Unowned,
    Shared,
    Last(Route),
}

struct Held<Source, Route> {
    route: Route,
    sources: BTreeSet<Source>,
}

pub(super) struct EligibleKeys<Source, Route> {
    keys: BTreeMap<u32, Held<Source, Route>>,
}

impl<Source, Route> Default for EligibleKeys<Source, Route> {
    fn default() -> Self {
        Self {
            keys: BTreeMap::new(),
        }
    }
}

impl<Source: Copy + Ord, Route: Eq> EligibleKeys<Source, Route> {
    /// Forget keys already balanced by another delivery boundary. This never
    /// releases input or changes ownership of the keys the caller retains.
    pub(super) fn retain_keys(&mut self, mut keep: impl FnMut(u32) -> bool) {
        self.keys.retain(|code, _| keep(*code));
    }

    /// The first eligible source owes one native Down even if XKB already
    /// contains a different, intercepted source's hold of the same code.
    pub(super) fn press(&mut self, source: Source, code: u32, route: Route) -> Press {
        match self.keys.entry(code) {
            Entry::Vacant(entry) => {
                entry.insert(Held {
                    route,
                    sources: BTreeSet::from([source]),
                });
                Press::First
            }
            Entry::Occupied(mut entry) => {
                let held = entry.get_mut();
                if held.route != route {
                    return Press::RouteChanged;
                }
                if held.sources.insert(source) {
                    Press::Shared
                } else {
                    Press::Duplicate
                }
            }
        }
    }

    /// Only a source whose press was admitted for native delivery owns a hold.
    /// The last eligible source owes the native Up, independently of XKB.
    pub(super) fn release(&mut self, source: Source, code: u32) -> Release<Route> {
        let Some(held) = self.keys.get_mut(&code) else {
            return Release::Unowned;
        };
        if !held.sources.remove(&source) {
            return Release::Unowned;
        }
        if !held.sources.is_empty() {
            return Release::Shared;
        }
        Release::Last(self.keys.remove(&code).unwrap().route)
    }

    /// Teardown touches only this source. Returned balances retain the old
    /// route; a caller must retire it there, never retarget it to a new client.
    pub(super) fn retire_source(&mut self, source: Source) -> Vec<(u32, Route)> {
        let codes = self
            .keys
            .iter()
            .filter_map(|(code, held)| held.sources.contains(&source).then_some(*code))
            .collect::<Vec<_>>();
        codes
            .into_iter()
            .filter_map(|code| match self.release(source, code) {
                Release::Last(route) => Some((code, route)),
                Release::Shared | Release::Unowned => None,
            })
            .collect()
    }
}

#[cfg(test)]
#[path = "eligible_keys_tests.rs"]
mod tests;
