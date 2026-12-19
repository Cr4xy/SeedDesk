//! The control groups a dedication is made of, as the kernel keeps them.
//!
//! [`Hierarchy`] is everything a dedication asks of the machine, so that the
//! broker decisions can be tested with recorded service calls and memberships.
//! [`SystemHierarchy`] reads the unified control-group hierarchy and `/proc`
//! and sends mutations to the installed fixed service. Groups are named as
//! `/proc/<pid>/cgroup` names them, from the hierarchy's root: `/user.slice/...`.

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

pub trait Hierarchy {
    /// Apply a broker-selected division; the installed service names the partition, authenticates,
    /// and moves its members itself.
    fn apply_serviced(
        &mut self,
        pid: u32,
        start: u64,
        cpus: &BTreeSet<u32>,
        between: &BTreeSet<u32>,
        settled: &BTreeSet<u32>,
    ) -> io::Result<String>;

    /// Release a service-issued group, including after its leader has ended.
    fn release_serviced(
        &mut self,
        group: &str,
        between: &BTreeSet<u32>,
        settled: &BTreeSet<u32>,
    ) -> io::Result<()>;

    /// Return the unified control group of pid, or None when the process has ended.
    fn group_of(&self, pid: u32) -> io::Result<Option<String>>;

    /// Confine an existing ordinary group to exactly cpus; errors if the kernel refuses or applies
    /// others.
    fn confine(&mut self, group: &str, cpus: &BTreeSet<u32>) -> io::Result<()>;

    /// Verify that the service removed group; errors if it still exists.
    fn remove(&mut self, group: &str) -> io::Result<()>;

    /// Kill every process in group and wait up to a bounded time until it holds none.
    fn end_all(&mut self, group: &str) -> io::Result<()>;

    fn top_level_groups(&self) -> io::Result<Vec<String>>;
}

#[derive(Clone, Debug)]
pub struct SystemHierarchy {
    cgroup_root: PathBuf,
    proc_root: PathBuf,
}

impl Default for SystemHierarchy {
    fn default() -> Self {
        Self::new()
    }
}

impl SystemHierarchy {
    #[must_use]
    pub fn new() -> Self {
        Self {
            cgroup_root: PathBuf::from("/sys/fs/cgroup"),
            proc_root: PathBuf::from("/proc"),
        }
    }

    /// The directory a group name stands for. A name that climbs out of the
    /// hierarchy is refused rather than followed.
    fn directory(&self, group: &str) -> io::Result<PathBuf> {
        let relative = Path::new(group.trim_start_matches('/'));
        if relative
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a control group name leaves the hierarchy",
            ));
        }
        Ok(self.cgroup_root.join(relative))
    }
}

impl Hierarchy for SystemHierarchy {
    fn apply_serviced(
        &mut self,
        pid: u32,
        start: u64,
        cpus: &BTreeSet<u32>,
        between: &BTreeSet<u32>,
        settled: &BTreeSet<u32>,
    ) -> io::Result<String> {
        super::privileged::apply(pid, start, cpus, between, settled)
    }

    fn release_serviced(
        &mut self,
        group: &str,
        between: &BTreeSet<u32>,
        settled: &BTreeSet<u32>,
    ) -> io::Result<()> {
        super::privileged::release(group, between, settled)
    }

    fn group_of(&self, pid: u32) -> io::Result<Option<String>> {
        match fs::read_to_string(self.proc_root.join(pid.to_string()).join("cgroup")) {
            Ok(membership) => Ok(unified_group(&membership).map(str::to_owned)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn confine(&mut self, group: &str, cpus: &BTreeSet<u32>) -> io::Result<()> {
        if group != "/seeddesk-background-work.service" {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        super::privileged::background(cpus)
    }

    fn remove(&mut self, group: &str) -> io::Result<()> {
        if self.directory(group)?.is_dir() {
            Err(io::Error::other(
                "the dedicated-core service must release this group",
            ))
        } else {
            Ok(())
        }
    }

    fn end_all(&mut self, group: &str) -> io::Result<()> {
        super::privileged::cleanup(group, true)
    }

    fn top_level_groups(&self) -> io::Result<Vec<String>> {
        let mut groups = Vec::new();
        for entry in fs::read_dir(&self.cgroup_root)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                if let Some(name) = entry.file_name().to_str() {
                    groups.push(format!("/{name}"));
                }
            }
        }
        groups.sort();
        Ok(groups)
    }
}

/// The unified group a `/proc/<pid>/cgroup` document names.
pub(super) fn unified_group(membership: &str) -> Option<&str> {
    membership
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .map(str::trim)
}
