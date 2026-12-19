//! Which whole cores a dedication takes, and where the desktop's reserve goes.
//!
//! The machine is already divided once: background work runs on every core
//! but the desktop's reserve, a few whole cores from the cache domain with the
//! most capacity (`crate::resource_control`). A dedication takes its cores from
//! the whole machine, reserve included, and the reserve moves out of its way,
//! so that a program asking for as many cores as the largest cache has can
//! have all of them, instead of being split across two caches.
//!
//! - **Whole cores, one cache if it can.** A dedication takes cores of the
//!   most capacious cache domain that has enough of them free, and spans
//!   domains only when none has. A program split across two caches waits on
//!   the slower one, which on a stacked-cache processor is most of what it was
//!   given the cores for.
//! - **The reserve stays its size and goes home when it can.** It returns to
//!   the cores it had before any dedication the moment none of them is
//!   dedicated. While one is, it takes first what a dedicated program's cache
//!   domain has left, so compilers stay off the cache that program uses, then
//!   whatever it already had.
//! - **Background work keeps at least one core.** No more than half of the
//!   cores are dedicated at once, and never so many that the reserve and one
//!   core for background work would not remain.
//!
//! Every function here is pure: the same machine and the same allocation give
//! the same answer.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{ensure, Result};

use crate::resource_control::{physical_cores, BackgroundCpuPartition};

#[derive(Clone, Debug, PartialEq, Eq)]
struct Core {
    cpus: BTreeSet<u32>,
    /// Its cache domain's place in [`CoreMap::domains`]: zero is the most
    /// capacious.
    domain: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoreMap {
    /// Ordered by their lowest CPU.
    cores: Vec<Core>,
    /// The cores of each last-level cache domain, the most capacious domain
    /// first, then by lowest CPU.
    domains: Vec<Vec<usize>>,
    /// The reserve as the launch placed it, before any dedication.
    home_reserve: BTreeSet<usize>,
    most_dedicated: usize,
}

/// Which cores are whose at one moment: the reserve's, and each dedication's
/// by its number. Every core in neither is background work's.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Allocation {
    reserve: BTreeSet<usize>,
    dedicated: BTreeMap<u64, BTreeSet<usize>>,
}

impl Allocation {
    #[must_use]
    pub fn cores_of(&self, dedication: u64) -> usize {
        self.dedicated.get(&dedication).map_or(0, BTreeSet::len)
    }
}

impl CoreMap {
    /// Discover the machine topology below cpu_root with the launch's partition; errors if
    /// unreadable or if the reserve is not made of whole cores.
    pub fn discover(cpu_root: &Path, partition: &BackgroundCpuPartition) -> Result<Self> {
        let cores = physical_cores(cpu_root, partition.schedulable())?;
        let reserve = partition
            .schedulable()
            .difference(partition.background())
            .copied()
            .collect::<BTreeSet<_>>();
        Self::from_topology(
            cores
                .into_iter()
                .map(|core| {
                    (
                        core.cpus,
                        core.last_level_cache,
                        core.last_level_cache_bytes,
                    )
                })
                .collect(),
            &reserve,
        )
    }

    /// Build a CoreMap from (core_cpus, llc_cpus, cache_bytes) tuples and reserve CPUs. Errors if a
    /// CPU belongs to two cores or the reserve splits a core.
    pub fn from_topology(
        mut cores: Vec<(BTreeSet<u32>, BTreeSet<u32>, u64)>,
        reserve: &BTreeSet<u32>,
    ) -> Result<Self> {
        ensure!(
            cores.iter().all(|(cpus, _, _)| !cpus.is_empty()),
            "a core has no CPU"
        );
        cores.sort_by_key(|(cpus, _, _)| cpus.first().copied());
        let mut seen = BTreeSet::new();
        for (cpus, _, _) in &cores {
            ensure!(
                cpus.iter().all(|cpu| seen.insert(*cpu)),
                "one CPU belongs to two cores"
            );
        }
        let mut domains = BTreeMap::<Vec<u32>, (u64, Vec<usize>)>::new();
        for (index, (_, cache, bytes)) in cores.iter().enumerate() {
            let key = cache.iter().copied().collect::<Vec<_>>();
            domains
                .entry(key)
                .or_insert_with(|| (*bytes, Vec::new()))
                .1
                .push(index);
        }
        let mut domains = domains.into_values().collect::<Vec<_>>();
        domains.sort_by(|(left_bytes, left), (right_bytes, right)| {
            right_bytes.cmp(left_bytes).then_with(|| left.cmp(right))
        });
        let mut placed = vec![0; cores.len()];
        for (rank, (_, members)) in domains.iter().enumerate() {
            for core in members {
                placed[*core] = rank;
            }
        }
        let cores = cores
            .into_iter()
            .zip(placed)
            .map(|((cpus, _, _), domain)| Core { cpus, domain })
            .collect::<Vec<_>>();
        let home_reserve = cores
            .iter()
            .enumerate()
            .filter(|(_, core)| !core.cpus.is_disjoint(reserve))
            .map(|(index, _)| index)
            .collect::<BTreeSet<_>>();
        ensure!(
            home_reserve
                .iter()
                .flat_map(|core| cores[*core].cpus.iter())
                .all(|cpu| reserve.contains(cpu)),
            "the desktop's reserve is not made of whole cores"
        );
        let most_dedicated = (cores.len() / 2).min(
            cores
                .len()
                .saturating_sub(home_reserve.len().saturating_add(1)),
        );
        Ok(Self {
            cores,
            domains: domains.into_iter().map(|(_, members)| members).collect(),
            home_reserve,
            most_dedicated,
        })
    }

    #[must_use]
    pub fn undivided(&self) -> Allocation {
        Allocation {
            reserve: self.home_reserve.clone(),
            dedicated: BTreeMap::new(),
        }
    }

    #[must_use]
    pub const fn most_dedicated(&self) -> usize {
        self.most_dedicated
    }

    /// The most cores `dedication` could hold, counting those it holds: what
    /// every other dedication leaves.
    #[must_use]
    pub fn most_for(&self, allocation: &Allocation, dedication: Option<u64>) -> usize {
        let others = allocation
            .dedicated
            .iter()
            .filter(|(number, _)| Some(**number) != dedication)
            .map(|(_, cores)| cores.len())
            .sum::<usize>();
        self.most_dedicated.saturating_sub(others)
    }

    /// The allocation in which `dedication` holds `count` cores, or nothing
    /// when that many are not free. A dedication that holds cores already
    /// keeps as many of them as it can.
    #[must_use]
    pub fn dedicate(
        &self,
        allocation: &Allocation,
        dedication: u64,
        count: usize,
    ) -> Option<Allocation> {
        if count == 0 {
            return Some(self.give_back(allocation, dedication));
        }
        if count > self.most_for(allocation, Some(dedication)) {
            return None;
        }
        let others = allocation
            .dedicated
            .iter()
            .filter(|(number, _)| **number != dedication)
            .flat_map(|(_, cores)| cores.iter().copied())
            .collect::<BTreeSet<_>>();
        let held = allocation
            .dedicated
            .get(&dedication)
            .cloned()
            .unwrap_or_default();
        // Its own cores first, then cores background work has, then the
        // reserve's, which has to move for them.
        let preference = |core: &usize| {
            (
                !held.contains(core),
                allocation.reserve.contains(core),
                *core,
            )
        };
        let chosen = self
            .domains
            .iter()
            .find_map(|members| {
                let mut free = members
                    .iter()
                    .copied()
                    .filter(|core| !others.contains(core))
                    .collect::<Vec<_>>();
                (free.len() >= count).then(|| {
                    free.sort_by_key(preference);
                    free.into_iter().take(count).collect::<BTreeSet<_>>()
                })
            })
            .unwrap_or_else(|| {
                let mut free = (0..self.cores.len())
                    .filter(|core| !others.contains(core))
                    .collect::<Vec<_>>();
                free.sort_by_key(|core| (self.cores[*core].domain, preference(core)));
                free.into_iter().take(count).collect()
            });
        let mut dedicated = allocation.dedicated.clone();
        dedicated.insert(dedication, chosen);
        Some(self.settle(dedicated, &allocation.reserve))
    }

    #[must_use]
    pub fn give_back(&self, allocation: &Allocation, dedication: u64) -> Allocation {
        let mut dedicated = allocation.dedicated.clone();
        dedicated.remove(&dedication);
        self.settle(dedicated, &allocation.reserve)
    }

    /// Place the reserve around the dedications.
    fn settle(
        &self,
        dedicated: BTreeMap<u64, BTreeSet<usize>>,
        reserve: &BTreeSet<usize>,
    ) -> Allocation {
        let taken = dedicated
            .values()
            .flatten()
            .copied()
            .collect::<BTreeSet<_>>();
        let reserve = if self.home_reserve.is_disjoint(&taken) {
            self.home_reserve.clone()
        } else {
            let used_domains = taken
                .iter()
                .map(|core| self.cores[*core].domain)
                .collect::<BTreeSet<_>>();
            let mut free = (0..self.cores.len())
                .filter(|core| !taken.contains(core))
                .collect::<Vec<_>>();
            free.sort_by_key(|core| {
                (
                    !used_domains.contains(&self.cores[*core].domain),
                    !self.home_reserve.contains(core),
                    !reserve.contains(core),
                    self.cores[*core].domain,
                    *core,
                )
            });
            free.into_iter().take(self.home_reserve.len()).collect()
        };
        Allocation { reserve, dedicated }
    }

    #[must_use]
    pub fn dedicated_cpus(&self, allocation: &Allocation, dedication: u64) -> BTreeSet<u32> {
        allocation
            .dedicated
            .get(&dedication)
            .map(|cores| self.cpus(cores.iter().copied()))
            .unwrap_or_default()
    }

    #[must_use]
    pub fn background_cpus(&self, allocation: &Allocation) -> BTreeSet<u32> {
        self.cpus((0..self.cores.len()).filter(|core| {
            !allocation.reserve.contains(core)
                && !allocation
                    .dedicated
                    .values()
                    .any(|cores| cores.contains(core))
        }))
    }

    /// CPUs background work may use while transitioning from before to after: excludes any core
    /// dedicated in either allocation (preventing overlap) and any core in after's reserve.
    #[must_use]
    pub fn background_cpus_between(
        &self,
        before: &Allocation,
        after: &Allocation,
    ) -> BTreeSet<u32> {
        self.cpus((0..self.cores.len()).filter(|core| {
            !after.reserve.contains(core)
                && !before.dedicated.values().any(|cores| cores.contains(core))
                && !after.dedicated.values().any(|cores| cores.contains(core))
        }))
    }

    #[must_use]
    pub fn reserve_cpus(&self, allocation: &Allocation) -> BTreeSet<u32> {
        self.cpus(allocation.reserve.iter().copied())
    }

    fn cpus(&self, cores: impl Iterator<Item = usize>) -> BTreeSet<u32> {
        cores
            .flat_map(|core| self.cores[core].cpus.iter().copied())
            .collect()
    }
}
