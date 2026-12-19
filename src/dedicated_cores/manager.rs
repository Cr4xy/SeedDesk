//! Making, changing and ending dedications.
//!
//! The installed service carries out each division as one transaction, in
//! this order, because the kernel may refuse a partition whose CPUs another
//! group still lists:
//!
//! 1. Background work's group is narrowed to the CPUs neither the old nor the
//!    new division gives to a dedication or the reserve.
//! 2. The partition is made, changed or taken apart.
//! 3. Background work's group is given exactly what the new division leaves
//!    it.
//!
//! The broker supplies the three CPU masks and keeps its allocation unchanged
//! when a service call fails. The service owns partition identity, member
//! authentication, placement, rollback and origin records.

use std::collections::BTreeMap;
use std::io;

use super::hierarchy::Hierarchy;
use super::plan::{Allocation, CoreMap};
use super::{CoresAnswer, CoresOutcome, DEDICATED_CORES_GROUP_PREFIX};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dedication {
    /// Its control group, from the hierarchy's root.
    pub group: String,
    /// The process the cores were asked for. They come back when it ends.
    pub pid: u32,
    pub start_ticks: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refused {
    pub outcome: CoresOutcome,
    pub detail: String,
}

impl Refused {
    fn new(outcome: CoresOutcome, detail: impl Into<String>) -> Self {
        Self {
            outcome,
            detail: detail.into(),
        }
    }

    fn failed(error: impl std::fmt::Display) -> Self {
        Self::new(CoresOutcome::Failed, error.to_string())
    }
}

pub struct DedicatedCores<H: Hierarchy> {
    hierarchy: H,
    map: CoreMap,
    background: String,
    allocation: Allocation,
    dedications: BTreeMap<u64, Dedication>,
    next: u64,
}

impl<H: Hierarchy> DedicatedCores<H> {
    pub fn new(hierarchy: H, map: CoreMap, background: String) -> Self {
        let allocation = map.undivided();
        Self {
            hierarchy,
            map,
            background,
            allocation,
            dedications: BTreeMap::new(),
            next: 1,
        }
    }

    pub fn hierarchy(&self) -> &H {
        &self.hierarchy
    }

    #[cfg(test)]
    pub(super) fn hierarchy_mut(&mut self) -> &mut H {
        &mut self.hierarchy
    }

    pub fn dedication(&self, number: u64) -> Option<&Dedication> {
        self.dedications.get(&number)
    }

    pub fn dedications(&self) -> impl Iterator<Item = (u64, &Dedication)> {
        self.dedications
            .iter()
            .map(|(number, dedication)| (*number, dedication))
    }

    pub fn background_cpus(&self) -> String {
        crate::resource_control::format_cpu_list(&self.map.background_cpus(&self.allocation))
    }

    fn dedication_of(&self, pid: u32) -> Result<Option<u64>, Refused> {
        let Some(group) = self.hierarchy.group_of(pid).map_err(Refused::failed)? else {
            return Ok(None);
        };
        Ok(self
            .dedications
            .iter()
            .find(|(_, dedication)| dedication.group == group)
            .map(|(number, _)| *number))
    }

    pub fn answer(&self, pid: u32, outcome: CoresOutcome) -> CoresAnswer {
        let dedication = self.dedication_of(pid).ok().flatten();
        let held = dedication.map_or(0, |number| self.allocation.cores_of(number));
        let most = self.map.most_for(&self.allocation, dedication);
        CoresAnswer {
            outcome,
            held: u8::try_from(held).unwrap_or(u8::MAX),
            most: u8::try_from(most).unwrap_or(u8::MAX),
        }
    }

    /// Give pid and everything it started count whole cores, or resize its dedication. Returns a
    /// new dedication number so the caller can watch that process for its end.
    pub fn dedicate(
        &mut self,
        pid: u32,
        start_ticks: u64,
        count: u8,
    ) -> Result<Option<u64>, Refused> {
        let count = usize::from(count);
        if count == 0 {
            return self.give_back(pid).map(|()| None);
        }
        if let Some(number) = self.dedication_of(pid)? {
            self.resize(number, count, pid, start_ticks)?;
            return Ok(None);
        }
        let number = self.next;
        let after = self
            .map
            .dedicate(&self.allocation, number, count)
            .ok_or_else(|| Refused::new(CoresOutcome::NotThatMany, "fewer cores are free"))?;
        let origin = self
            .hierarchy
            .group_of(pid)
            .map_err(Refused::failed)?
            .ok_or_else(|| Refused::new(CoresOutcome::Gone, "the process has ended"))?;
        if self.is_background(&origin) {
            return Err(Refused::new(
                CoresOutcome::BackgroundWork,
                "the process is background work",
            ));
        }
        let cpus = self.map.dedicated_cpus(&after, number);
        let between = self.map.background_cpus_between(&self.allocation, &after);
        let settled = self.map.background_cpus(&after);
        let group = self
            .hierarchy
            .apply_serviced(pid, start_ticks, &cpus, &between, &settled)
            .map_err(Refused::failed)?;
        self.dedications.insert(
            number,
            Dedication {
                group,
                pid,
                start_ticks,
            },
        );
        self.next += 1;
        self.allocation = after;
        Ok(Some(number))
    }

    /// Give back the cores of pid's dedication; intentionally succeeds as a no-op if pid is in
    /// none.
    pub fn give_back(&mut self, pid: u32) -> Result<(), Refused> {
        match self.dedication_of(pid)? {
            Some(number) => self.dissolve(number),
            None => Ok(()),
        }
    }

    /// Release a dedication whose process ended, returning any surviving descendants where they
    /// came from; if the machine refuses, the dedication stays active.
    pub fn ended(&mut self, number: u64) -> Result<(), Refused> {
        self.dissolve(number)
    }

    fn resize(&mut self, number: u64, count: usize, pid: u32, start: u64) -> Result<(), Refused> {
        let after = self
            .map
            .dedicate(&self.allocation, number, count)
            .ok_or_else(|| Refused::new(CoresOutcome::NotThatMany, "fewer cores are free"))?;
        let group = self.dedications[&number].group.clone();
        let cpus = self.map.dedicated_cpus(&after, number);
        let between = self.map.background_cpus_between(&self.allocation, &after);
        let settled = self.map.background_cpus(&after);
        let applied = self
            .hierarchy
            .apply_serviced(pid, start, &cpus, &between, &settled)
            .map_err(Refused::failed)?;
        if applied != group {
            return Err(Refused::failed(
                "the dedicated-core service changed the partition identity",
            ));
        }
        self.allocation = after;
        Ok(())
    }

    fn dissolve(&mut self, number: u64) -> Result<(), Refused> {
        let Some(dedication) = self.dedications.get(&number).cloned() else {
            return Ok(());
        };
        let after = self.map.give_back(&self.allocation, number);
        let between = self.map.background_cpus_between(&self.allocation, &after);
        let settled = self.map.background_cpus(&after);
        self.hierarchy
            .release_serviced(&dedication.group, &between, &settled)
            .map_err(Refused::failed)?;
        self.allocation = after;
        self.dedications.remove(&number);
        Ok(())
    }

    fn is_background(&self, group: &str) -> bool {
        group == self.background
            || group
                .strip_prefix(self.background.as_str())
                .is_some_and(|below| below.starts_with('/'))
    }
}

#[must_use]
pub fn is_dedication_group(group: &str) -> bool {
    group
        .strip_prefix('/')
        .and_then(|name| name.strip_prefix(DEDICATED_CORES_GROUP_PREFIX))
        .is_some_and(|number| {
            !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
        })
}

/// End every process an earlier broker's dedications still hold, and take
/// their groups away: what a broker that starts finds of one that is gone.
pub fn end_every_group(hierarchy: &mut impl Hierarchy) -> Vec<(String, io::Result<()>)> {
    dedication_groups(hierarchy)
        .into_iter()
        .map(|group| {
            let result = hierarchy
                .end_all(&group)
                .and_then(|()| hierarchy.remove(&group));
            (group, result)
        })
        .collect()
}

fn dedication_groups(hierarchy: &impl Hierarchy) -> Vec<String> {
    hierarchy
        .top_level_groups()
        .unwrap_or_default()
        .into_iter()
        .filter(|group| is_dedication_group(group))
        .collect()
}
