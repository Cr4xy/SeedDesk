//! The process list as a flat list, as a tree of which process started which,
//! or grouped into the applications the processes belong to.
//!
//! **Tree** puts every process under its parent. Linux remembers a process's
//! parent as it is now, not as it was: a process whose parent ended is handed
//! to a caretaker, usually the login's service manager or the machine's first
//! process, and stands under that from then on. A parent must also have
//! started no later than its child, or its number was handed out again after
//! the child's real parent ended, and the child stands at the top instead.
//!
//! **Apps** puts the processes of one application together: those sharing a
//! control group, which is how SeedDesk, the service manager and the desktop
//! keep each application's processes apart. Inside an application they stand
//! as they do in the tree, and the application's oldest topmost process heads
//! it. Another machine's processes come without their control groups, and are
//! grouped by name instead.
//!
//! A closed branch stands for everything under it: its row shows the whole
//! branch's processor, memory and thread figures, and how many processes it
//! hides, so a browser's two dozen processes read as one row of what the
//! browser takes. An open branch's row shows the process's own figures again,
//! so every figure on the screen counts what stands in its row and nothing is
//! counted twice. Siblings are ordered by the sorted column, comparing what
//! their rows show.
//!
//! Which branches start open is chosen so the rows worth reading are in sight
//! without a click: in **Tree**, a process opens when something it started
//! belongs to another application — the service managers and launchers whose
//! children are what the person runs — and an application's own branch stays
//! closed, kernel threads included. In **Apps** every application starts
//! closed. A branch the person opened or closed stays as they left it while
//! its process runs.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};

use seeddesk_app_widgets::outline::{Branch, Forest};

use crate::system::{ProcessDisk, ProcessNetwork, ProcessReading};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Arrangement {
    #[default]
    List,
    Tree,
    Apps,
}

impl Arrangement {
    pub const ALL: [Self; 3] = [Self::List, Self::Tree, Self::Apps];

    pub fn label(self) -> &'static str {
        match self {
            Self::List => crate::locale::text("List"),
            Self::Tree => crate::locale::text("Tree"),
            Self::Apps => crate::locale::text("Apps"),
        }
    }

    pub fn command(self) -> &'static str {
        match self {
            Self::List => crate::locale::text("Show processes as a list"),
            Self::Tree => crate::locale::text("Show processes as a tree"),
            Self::Apps => crate::locale::text("Show processes by app"),
        }
    }

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|each| *each == self).unwrap_or(0)
    }

    /// Which processes stand under which when a branch is ended: the tree,
    /// in the list as well, since a list has no branches of its own.
    const fn branches(self) -> Self {
        match self {
            Self::List | Self::Tree => Self::Tree,
            Self::Apps => Self::Apps,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shape {
    pub depth: usize,
    pub branch: Branch,
    /// Whether it is in the list only because a process the filter matches
    /// stands under it.
    pub context: bool,
}

impl Shape {
    pub const FLAT: Self = Self {
        depth: 0,
        branch: Branch::Leaf,
        context: false,
    };
}

pub type Identity = (i32, u64);

pub fn identity(reading: &ProcessReading) -> Identity {
    (reading.process.pid, reading.process.start_ticks)
}

#[derive(Clone, Debug, Default)]
pub struct Opened {
    tree: BTreeMap<Identity, bool>,
    apps: BTreeMap<Identity, bool>,
}

impl Opened {
    fn map(&self, arrangement: Arrangement) -> Option<&BTreeMap<Identity, bool>> {
        match arrangement {
            Arrangement::List => None,
            Arrangement::Tree => Some(&self.tree),
            Arrangement::Apps => Some(&self.apps),
        }
    }

    pub fn get(&self, arrangement: Arrangement, process: Identity) -> Option<bool> {
        self.map(arrangement)?.get(&process).copied()
    }

    pub fn set(&mut self, arrangement: Arrangement, process: Identity, open: bool) {
        let map = match arrangement {
            Arrangement::List => return,
            Arrangement::Tree => &mut self.tree,
            Arrangement::Apps => &mut self.apps,
        };
        map.insert(process, open);
    }

    pub fn retain(&mut self, running: impl Fn(&Identity) -> bool) {
        self.tree.retain(|process, _| running(process));
        self.apps.retain(|process, _| running(process));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Application<'a> {
    ControlGroup(u64),
    Kernel,
    /// A process whose control group is not known, by its name.
    Named(&'a str),
}

fn application(reading: &ProcessReading) -> Application<'_> {
    if let Some(id) = reading.network_cgroup {
        return Application::ControlGroup(id);
    }
    let command = &reading.process.command;
    if command.starts_with('[') && command.ends_with(']') {
        Application::Kernel
    } else {
        Application::Named(&reading.process.name)
    }
}

/// Each process's parent in the list, where the parent is listed and
/// started no later than it.
fn parents(processes: &[ProcessReading]) -> Vec<Option<usize>> {
    let by_pid: HashMap<i32, usize> = processes
        .iter()
        .enumerate()
        .map(|(index, reading)| (reading.process.pid, index))
        .collect();
    processes
        .iter()
        .enumerate()
        .map(|(index, reading)| {
            by_pid
                .get(&reading.process.parent)
                .copied()
                .filter(|parent| {
                    *parent != index
                        && processes[*parent].process.start_ticks <= reading.process.start_ticks
                })
        })
        .collect()
}

fn forest(arrangement: Arrangement, processes: &[ProcessReading]) -> Forest {
    let tree = parents(processes);
    match arrangement {
        Arrangement::List => Forest::new(processes.len(), |_| None),
        Arrangement::Tree => Forest::new(processes.len(), |index| tree[index]),
        Arrangement::Apps => {
            let groups: Vec<Application<'_>> = processes.iter().map(application).collect();
            let within =
                |index: usize| tree[index].filter(|parent| groups[*parent] == groups[index]);
            // Every application is headed by its oldest process among those
            // standing under no other process of it.
            let mut heads: HashMap<Application<'_>, usize> = HashMap::new();
            for index in (0..processes.len()).filter(|index| within(*index).is_none()) {
                let older = |other: usize| {
                    let key =
                        |at: usize| (processes[at].process.start_ticks, processes[at].process.pid);
                    key(index) < key(other)
                };
                heads
                    .entry(groups[index])
                    .and_modify(|head| {
                        if older(*head) {
                            *head = index;
                        }
                    })
                    .or_insert(index);
            }
            Forest::new(processes.len(), |index| {
                within(index).or_else(|| {
                    heads
                        .get(&groups[index])
                        .copied()
                        .filter(|head| *head != index)
                })
            })
        }
    }
}

pub struct Arranged {
    pub rows: Vec<ProcessReading>,
    pub shapes: Vec<Shape>,
}

pub fn arrange(
    arrangement: Arrangement,
    processes: &[ProcessReading],
    filtering: bool,
    matches: impl Fn(&ProcessReading) -> bool,
    opened: &Opened,
    compare: impl Fn(&ProcessReading, &ProcessReading) -> Ordering,
) -> Arranged {
    if arrangement == Arrangement::List {
        let mut rows: Vec<ProcessReading> = processes
            .iter()
            .filter(|reading| !filtering || matches(reading))
            .cloned()
            .collect();
        rows.sort_by(|left, right| compare(left, right));
        let shapes = vec![Shape::FLAT; rows.len()];
        return Arranged { rows, shapes };
    }
    let forest = forest(arrangement, processes);
    let order = forest.bottom_up();
    let matched: Vec<bool> = processes
        .iter()
        .map(|reading| !filtering || matches(reading))
        .collect();
    let mut wanted = matched.clone();
    // Whether anything under each process belongs to another application.
    let groups: Vec<Application<'_>> = processes.iter().map(application).collect();
    let mut crosses = vec![false; processes.len()];
    let mut totals: Vec<Totals> = processes.iter().map(Totals::of).collect();
    for at in order {
        if let Some(parent) = forest.parent(at) {
            wanted[parent] |= wanted[at];
            crosses[parent] |= crosses[at] || groups[at] != groups[parent];
            let branch = totals[at];
            totals[parent].add(&branch);
        }
    }
    let open = |index: usize| {
        // A filtered list shows every match where it stands.
        if filtering {
            return true;
        }
        opened
            .get(arrangement, identity(&processes[index]))
            .unwrap_or(match arrangement {
                Arrangement::Apps => forest.parent(index).is_some(),
                Arrangement::List | Arrangement::Tree => crosses[index],
            })
    };
    let shown: Vec<ProcessReading> = processes
        .iter()
        .enumerate()
        .map(|(index, reading)| {
            if forest.children(index).is_empty() || open(index) {
                reading.clone()
            } else {
                totals[index].over(reading)
            }
        })
        .collect();
    let placed = forest.rows(
        |index| wanted[index],
        open,
        |left, right| compare(&shown[left], &shown[right]),
    );
    let shapes = placed
        .iter()
        .map(|row| Shape {
            depth: row.depth,
            // A filtered list shows each match where it stands, so it has no
            // branch to open or close.
            branch: if filtering { Branch::Leaf } else { row.branch },
            context: !matched[row.item],
        })
        .collect();
    let mut shown: Vec<Option<ProcessReading>> = shown.into_iter().map(Some).collect();
    let rows = placed
        .iter()
        .filter_map(|row| shown[row.item].take())
        .collect();
    Arranged { rows, shapes }
}

/// The process `process` and everything under it in `arrangement`'s
/// branches, it first and each process before those under it; nothing when
/// it is not listed.
pub fn branch(
    arrangement: Arrangement,
    processes: &[ProcessReading],
    process: Identity,
) -> Option<Vec<Identity>> {
    let index = processes
        .iter()
        .position(|reading| identity(reading) == process)?;
    let forest = forest(arrangement.branches(), processes);
    Some(
        std::iter::once(index)
            .chain(forest.descendants(index))
            .map(|at| identity(&processes[at]))
            .collect(),
    )
}

/// The processes `process` stands under in `arrangement`, nearest first.
pub fn ancestors(
    arrangement: Arrangement,
    processes: &[ProcessReading],
    process: Identity,
) -> Vec<Identity> {
    let Some(index) = processes
        .iter()
        .position(|reading| identity(reading) == process)
    else {
        return Vec::new();
    };
    let forest = forest(arrangement, processes);
    forest
        .ancestors(index)
        .map(|at| identity(&processes[at]))
        .collect()
}

#[derive(Clone, Copy, Debug, Default)]
struct Totals {
    load: Option<f64>,
    gpu: Option<f64>,
    vram: Option<u64>,
    memory: u64,
    threads: u32,
    network: Option<ProcessNetwork>,
    disk: Option<ProcessDisk>,
}

fn combine<T>(left: Option<T>, right: Option<T>, add: impl FnOnce(T, T) -> T) -> Option<T> {
    match (left, right) {
        (Some(left), Some(right)) => Some(add(left, right)),
        (one, other) => one.or(other),
    }
}

fn sum<T: std::ops::Add<Output = T>>(left: Option<T>, right: Option<T>) -> Option<T> {
    combine(left, right, std::ops::Add::add)
}

impl Totals {
    fn of(reading: &ProcessReading) -> Self {
        Self {
            load: reading.load,
            gpu: reading.gpu,
            vram: reading.vram,
            memory: reading.process.memory,
            threads: reading.process.threads,
            network: reading.network,
            disk: reading.disk,
        }
    }

    fn add(&mut self, other: &Self) {
        self.load = sum(self.load, other.load);
        self.gpu = sum(self.gpu, other.gpu);
        self.vram = combine(self.vram, other.vram, u64::saturating_add);
        self.memory = self.memory.saturating_add(other.memory);
        self.threads = self.threads.saturating_add(other.threads);
        self.network = combine(self.network, other.network, |left, right| ProcessNetwork {
            received_per_second: left
                .received_per_second
                .saturating_add(right.received_per_second),
            sent_per_second: left.sent_per_second.saturating_add(right.sent_per_second),
        });
        self.disk = combine(self.disk, other.disk, |left, right| ProcessDisk {
            read_per_second: left.read_per_second.saturating_add(right.read_per_second),
            written_per_second: left
                .written_per_second
                .saturating_add(right.written_per_second),
            waited: sum(left.waited, right.waited),
        });
    }

    fn over(&self, reading: &ProcessReading) -> ProcessReading {
        let mut shown = reading.clone();
        shown.load = self.load;
        shown.gpu = self.gpu;
        shown.vram = self.vram;
        shown.process.memory = self.memory;
        shown.process.threads = self.threads;
        shown.network = self.network;
        shown.disk = self.disk;
        shown
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::Process;

    fn process(
        pid: i32,
        parent: i32,
        name: &str,
        cgroup: Option<u64>,
        started: u64,
        load: f64,
        memory: u64,
    ) -> ProcessReading {
        ProcessReading {
            process: Process {
                pid,
                parent,
                name: name.into(),
                command: format!("/usr/bin/{name}"),
                start_ticks: started,
                memory,
                threads: 1,
                ..Process::default()
            },
            load: Some(load),
            network_cgroup: cgroup,
            ..ProcessReading::default()
        }
    }

    fn kernel(pid: i32, parent: i32, name: &str) -> ProcessReading {
        let mut reading = process(pid, parent, name, None, 1, 0.0, 0);
        reading.process.command = format!("[{name}]");
        reading
    }

    fn machine() -> Vec<ProcessReading> {
        vec![
            process(1, 0, "systemd", Some(10), 1, 0.0, 100),
            kernel(2, 0, "kthreadd"),
            kernel(3, 2, "kworker"),
            process(100, 1, "systemd", Some(20), 5, 0.0, 50),
            process(200, 100, "brave", Some(30), 10, 0.10, 1_000),
            process(201, 200, "brave", Some(30), 11, 0.20, 2_000),
            process(202, 200, "brave", Some(30), 12, 0.05, 500),
            process(203, 201, "brave", Some(30), 13, 0.01, 100),
            process(300, 100, "seedterm", Some(40), 20, 0.02, 300),
            process(301, 300, "vim", Some(40), 21, 0.0, 30),
        ]
    }

    fn by_load(left: &ProcessReading, right: &ProcessReading) -> Ordering {
        right
            .load_or_zero()
            .total_cmp(&left.load_or_zero())
            .then_with(|| left.process.pid.cmp(&right.process.pid))
    }

    fn arranged(
        arrangement: Arrangement,
        processes: &[ProcessReading],
        filter: Option<&str>,
        opened: &Opened,
    ) -> Arranged {
        arrange(
            arrangement,
            processes,
            filter.is_some(),
            |reading| filter.is_some_and(|name| reading.process.name == name),
            opened,
            by_load,
        )
    }

    fn rows(arranged: &Arranged) -> Vec<(i32, usize)> {
        arranged
            .rows
            .iter()
            .zip(&arranged.shapes)
            .map(|(row, shape)| (row.process.pid, shape.depth))
            .collect()
    }

    #[test]
    fn the_tree_opens_the_launchers_and_closes_each_application_on_its_own_figures() {
        let machine = machine();
        let tree = arranged(Arrangement::Tree, &machine, None, &Opened::default());
        // systemd and the login's service manager start applications of
        // other groups, so they stand open; the browser, the terminal and
        // the kernel's threads stand closed, the busiest first.
        assert_eq!(rows(&tree), [(1, 0), (100, 1), (200, 2), (300, 2), (2, 0)]);
        let browser = &tree.rows[2];
        assert_eq!(tree.shapes[2].branch, Branch::Closed { hidden: 3 });
        assert!(
            (browser.load.unwrap() - 0.36).abs() < 1e-9,
            "the whole browser's load"
        );
        assert_eq!(browser.process.memory, 3_600);
        assert_eq!(browser.process.threads, 4);
        assert_eq!(browser.process.name, "brave");
        assert_eq!(tree.shapes[4].branch, Branch::Closed { hidden: 1 });
        // An open row shows the process's own figures.
        assert_eq!(tree.rows[1].process.memory, 50);
    }

    #[test]
    fn an_opened_branch_orders_its_children_by_their_own_rows() {
        let machine = machine();
        let mut opened = Opened::default();
        opened.set(Arrangement::Tree, (200, 10), true);
        let tree = arranged(Arrangement::Tree, &machine, None, &opened);
        // 201 stands closed over 203 and outweighs its sibling 202.
        assert_eq!(
            rows(&tree),
            [
                (1, 0),
                (100, 1),
                (200, 2),
                (201, 3),
                (202, 3),
                (300, 2),
                (2, 0)
            ]
        );
        assert_eq!(
            tree.rows[2].process.memory, 1_000,
            "the open browser's own memory"
        );
        assert_eq!(tree.rows[3].process.memory, 2_100, "201 with 203 under it");
    }

    #[test]
    fn apps_heads_each_application_by_its_oldest_process_and_starts_closed() {
        let machine = machine();
        let apps = arranged(Arrangement::Apps, &machine, None, &Opened::default());
        assert_eq!(rows(&apps), [(200, 0), (300, 0), (1, 0), (2, 0), (100, 0)]);
        assert_eq!(apps.shapes[0].branch, Branch::Closed { hidden: 3 });
        assert_eq!(
            apps.shapes[2].branch,
            Branch::Leaf,
            "systemd is alone in its group"
        );
        let mut opened = Opened::default();
        opened.set(Arrangement::Apps, (200, 10), true);
        let open = arranged(Arrangement::Apps, &machine, None, &opened);
        assert_eq!(
            &rows(&open)[..5],
            [(200, 0), (201, 1), (203, 2), (202, 1), (300, 0)]
        );
    }

    #[test]
    fn a_filter_keeps_each_match_where_it_stands_with_the_rows_above_it() {
        let machine = machine();
        let tree = arranged(Arrangement::Tree, &machine, Some("vim"), &Opened::default());
        assert_eq!(rows(&tree), [(1, 0), (100, 1), (300, 2), (301, 3)]);
        let context: Vec<bool> = tree.shapes.iter().map(|shape| shape.context).collect();
        assert_eq!(context, [true, true, true, false]);
        assert!(
            tree.shapes.iter().all(|shape| shape.branch == Branch::Leaf),
            "nothing to open or close while filtering"
        );
        assert_eq!(
            tree.rows[2].process.memory, 300,
            "nothing is added up while filtering"
        );
    }

    #[test]
    fn a_reused_parent_number_does_not_adopt_an_older_process() {
        let processes = vec![
            process(1, 0, "systemd", Some(10), 1, 0.0, 0),
            process(40, 1, "newer", Some(11), 30, 0.0, 0),
            process(50, 40, "orphan", Some(12), 20, 0.0, 0),
        ];
        let tree = arranged(Arrangement::Tree, &processes, None, &Opened::default());
        assert!(tree
            .rows
            .iter()
            .zip(&tree.shapes)
            .any(|(row, shape)| row.process.pid == 50 && shape.depth == 0));
    }

    #[test]
    fn another_machines_processes_group_by_name_and_kernel_threads_together() {
        let mut machine = machine();
        for reading in &mut machine {
            reading.network_cgroup = None;
        }
        let tree = arranged(Arrangement::Tree, &machine, None, &Opened::default());
        let closed: Vec<i32> = tree
            .rows
            .iter()
            .zip(&tree.shapes)
            .filter(|(_, shape)| matches!(shape.branch, Branch::Closed { .. }))
            .map(|(row, _)| row.process.pid)
            .collect();
        assert_eq!(
            closed,
            [200, 2],
            "the browser and the kernel close; the terminal opens on vim"
        );
    }

    #[test]
    fn a_branch_to_end_is_the_process_and_everything_under_it() {
        let machine = machine();
        assert_eq!(
            branch(Arrangement::List, &machine, (200, 10)).unwrap(),
            [(200, 10), (201, 11), (203, 13), (202, 12)]
        );
        assert_eq!(
            branch(Arrangement::Tree, &machine, (301, 21)).unwrap(),
            [(301, 21)]
        );
        assert_eq!(
            branch(Arrangement::Apps, &machine, (100, 5)).unwrap(),
            [(100, 5)]
        );
        assert_eq!(branch(Arrangement::Tree, &machine, (100, 99)), None);
        assert_eq!(
            ancestors(Arrangement::Tree, &machine, (203, 13)),
            [(201, 11), (200, 10), (100, 5), (1, 1)]
        );
    }
}
