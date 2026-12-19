//! For agent launches (`PURPOSE_ENV == AGENT_PURPOSE`, Mutator's Open in CLI), each tab gets a
//! child cgroup (xattr `MARK` set before entry only on the agent's tab); non-agent launches share
//! the launch cgroup for Task Manager network accounting.
//! Creation/marking is best-effort (falls back to SeedTerm's own cgroup on failure), and processes
//! remain in their cgroup across detach/reparenting.

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

/// Where the launch says what it is for; the desktop sets it only for a
/// launch asked for with a purpose (`LAUNCH_PURPOSE_ENV` in the desktop).
pub const PURPOSE_ENV: &str = "SEEDDESK_LAUNCH_PURPOSE";
pub const AGENT_PURPOSE: &str = "agent";
/// The extended attribute on an agent tab's group, and the value SeedTerm
/// gives it. No code reads it today.
pub const MARK: &str = "user.seeddesk.provenance";
pub const AGENT_TERMINAL: &[u8] = b"agent-terminal";
const CGROUP_ROOT: &str = "/sys/fs/cgroup";

pub fn launched_for_agent(purpose: Option<&std::ffi::OsStr>) -> bool {
    purpose.is_some_and(|purpose| purpose == AGENT_PURPOSE)
}

/// What this process was launched for, said once at start, before any tab
/// opens; never said is an ordinary launch.
static AGENT_LAUNCH: OnceLock<bool> = OnceLock::new();

pub fn remember_launch(agent: bool) {
    let _ = AGENT_LAUNCH.set(agent);
}

pub fn for_tab(agents_tab: bool) -> Option<TabGroup> {
    group_for(
        AGENT_LAUNCH.get().copied().unwrap_or(false),
        agents_tab,
        TabGroup::make,
    )
}

fn group_for(
    agent_launch: bool,
    agents_tab: bool,
    make: impl FnOnce(bool) -> Option<TabGroup>,
) -> Option<TabGroup> {
    if agent_launch || agents_tab {
        make(agents_tab)
    } else {
        None
    }
}

/// One tab's group: its folder, and its member list held open so the tab's
/// first process can enter it between fork and exec with one write.
pub struct TabGroup {
    path: PathBuf,
    members: File,
}

impl TabGroup {
    fn make(agent: bool) -> Option<Self> {
        #[cfg(test)]
        ASKED.with(|asked| asked.borrow_mut().push(agent));
        let own = std::fs::read("/proc/self/cgroup").ok()?;
        Self::make_below(&own_group(&own, Path::new(CGROUP_ROOT))?, agent)
    }

    pub fn make_below(parent: &Path, agent: bool) -> Option<Self> {
        Self::make_with(parent, agent, |path| {
            OpenOptions::new()
                .write(true)
                .open(path.join("cgroup.procs"))
                .ok()
        })
    }

    fn make_with(
        parent: &Path,
        agent: bool,
        open: impl FnOnce(&Path) -> Option<File>,
    ) -> Option<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        // The process number keeps two SeedTerms launched into one group
        // apart; the count keeps this one's tabs apart.
        let path = parent.join(format!(
            "tab-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).ok()?;
        let made = (|| {
            if agent {
                // Before the member list is open, so before any process can
                // be in the group: no process of the tab is ever unmarked.
                rustix::fs::setxattr(&path, MARK, AGENT_TERMINAL, rustix::fs::XattrFlags::CREATE)
                    .ok()?;
            }
            open(&path)
        })();
        match made {
            Some(members) => Some(Self { path, members }),
            None => {
                let _ = std::fs::remove_dir(&path);
                None
            }
        }
    }

    /// A copy of the member list for the child to write itself into; it is
    /// closed by the child's exec.
    pub fn members(&self) -> Option<File> {
        self.members.try_clone().ok()
    }

    #[cfg(test)]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TabGroup {
    /// Removed once the tab is gone; a group whose work still runs (a run the
    /// tab detached) cannot be and stays, still the tab's, until the desktop
    /// removes the launch's groups when the last of its processes has ended.
    fn drop(&mut self) {
        let _ = std::fs::remove_dir(&self.path);
    }
}

#[cfg(test)]
thread_local! {
    /// Every group this thread's tabs asked [`TabGroup::make`] for, `true`
    /// for one marked as an agent's: what a tab asked for, seen whether or not
    /// the machine the test runs on lets a group be made.
    static ASKED: std::cell::RefCell<Vec<bool>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
pub fn asked_for() -> Vec<bool> {
    ASKED.with(|asked| std::mem::take(&mut *asked.borrow_mut()))
}

/// The folder of the group a process lives in, from its `/proc/<pid>/cgroup`:
/// the unified hierarchy's line, below `root`. Never the hierarchy's own root,
/// where no process may make a group of its own.
pub fn own_group(cgroup: &[u8], root: &Path) -> Option<PathBuf> {
    let text = std::str::from_utf8(cgroup).ok()?;
    let group = text.lines().find_map(|line| line.strip_prefix("0::"))?;
    let relative = group.trim_start_matches('/');
    if relative.is_empty()
        || relative
            .split('/')
            .any(|part| part.is_empty() || part == "..")
    {
        return None;
    }
    Some(root.join(relative))
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_app_storage::test_support::Directory;

    #[test]
    fn only_a_launch_for_an_agent_gives_its_tabs_groups() {
        for (agent_launch, agents_tab, wanted) in [
            (true, true, vec![true]),
            (true, false, vec![false]),
            (false, false, vec![]),
        ] {
            let mut asked = Vec::new();
            let group = group_for(agent_launch, agents_tab, |marked| {
                asked.push(marked);
                None
            });
            assert!(group.is_none());
            assert_eq!(
                asked, wanted,
                "launch for an agent: {agent_launch}, the agent's tab: {agents_tab}"
            );
        }
    }

    #[test]
    fn only_the_agent_purpose_marks_a_launch() {
        assert!(launched_for_agent(Some(std::ffi::OsStr::new("agent"))));
        for other in ["", "Agent", "agent ", "gate"] {
            assert!(
                !launched_for_agent(Some(std::ffi::OsStr::new(other))),
                "{other:?}"
            );
        }
        assert!(!launched_for_agent(None));
    }

    #[test]
    fn the_own_group_is_the_unified_hierarchys_line_and_never_its_root() {
        let root = Path::new("/sys/fs/cgroup");
        assert_eq!(
            own_group(
                b"0::/user.slice/s.scope/seeddesk/seeddesk-applications/launch-180\n",
                root
            ),
            Some(PathBuf::from(
                "/sys/fs/cgroup/user.slice/s.scope/seeddesk/seeddesk-applications/launch-180"
            ))
        );
        assert_eq!(
            own_group(b"12:pids:/x\n0::/a/b\n", root),
            Some(PathBuf::from("/sys/fs/cgroup/a/b"))
        );
        for refused in [
            &b"0::/\n"[..],
            b"1:name=systemd:/a\n",
            b"0::/a/../b\n",
            b"0::/a//b\n",
            b"\xff",
        ] {
            assert_eq!(own_group(refused, root), None, "{refused:?}");
        }
    }

    #[test]
    fn a_group_that_cannot_take_members_is_removed_again() {
        let parent = Directory::new("seedterm-tab-group-no-members");
        assert!(TabGroup::make_below(&parent.path, false).is_none());
        assert!(TabGroup::make_below(&parent.path, true).is_none());
        assert_eq!(std::fs::read_dir(&parent.path).unwrap().count(), 0);
    }

    fn mark_of(path: &Path) -> Option<Vec<u8>> {
        let mut value = [0_u8; 64];
        let length = rustix::fs::getxattr(path, MARK, &mut value).ok()?;
        Some(value[..length].to_vec())
    }

    fn stand_in(parent: &Path, agent: bool, seen: &mut Option<Option<Vec<u8>>>) -> TabGroup {
        TabGroup::make_with(parent, agent, |path| {
            *seen = Some(mark_of(path));
            let members = path.join("cgroup.procs");
            // The kernel's member list exists with its group; a plain folder's
            // is made here, empty.
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(members)
                .ok()
        })
        .expect("a group in a writable folder")
    }

    #[test]
    fn only_an_agents_tab_is_marked_and_before_anything_can_enter_it() {
        let parent = Directory::new("seedterm-tab-group-marked");
        let mut seen = None;
        let agent = stand_in(&parent.path, true, &mut seen);
        assert_eq!(
            seen,
            Some(Some(AGENT_TERMINAL.to_vec())),
            "the member list was opened before the mark was set"
        );
        let plain = stand_in(&parent.path, false, &mut seen);
        assert_eq!(seen, Some(None), "a tab not opened for an agent was marked");
        assert_ne!(agent.path(), plain.path(), "two tabs shared a group");
        // Work the tab detached keeps the kernel's group from going.
        let kept = agent.path().to_path_buf();
        drop(agent);
        assert!(kept.exists(), "a group with work left in it was taken away");
        // A group with nothing left in it goes with its tab.
        let emptied = plain.path().to_path_buf();
        std::fs::remove_file(emptied.join("cgroup.procs")).unwrap();
        drop(plain);
        assert!(!emptied.exists(), "an emptied tab's group stayed");
    }
}
