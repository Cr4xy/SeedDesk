//! The process list as a flat list, as a tree of which process started which,
//! or grouped into the applications the processes belong to.
//!
//! **Tree** puts every process under its parent. Linux remembers a process's
//! parent as it is now, not as it was: a process whose parent ended is handed
//! to a caretaker, usually the login's service manager or the machine's first
//! process, and stands under that from then on. A parent must also have
//! started no later than its child, or its number was handed out again after
//! the child's real parent ended, and the child stands at the top instead.
//! Every row of it is one process.
//!
//! **Apps** puts the processes of one application together: those sharing a
//! control group, which is how SeedDesk, the service manager and the desktop
//! keep each application's processes apart. Another machine's processes come
//! without their control groups, and are grouped by name instead. An
//! application of several processes has a row of its own, which is the
//! application and no process of it: it adds up everything the application
//! takes, open or closed, and each of its processes, the oldest included, is
//! a row under it with that process's own figures. An application of one
//! process is that process's row. Either is called by the title the catalog
//! gives it, or else by the name of its oldest process standing under no
//! other process of it, which heads it.
//!
//! In **Tree**, a closed branch stands for everything under it: its row shows
//! the whole branch's processor, memory, thread, storage, network and graphics
//! figures, and how many
//! processes it hides. An open branch's row shows the process's own figures,
//! since those of the rest stand in the rows under it.
//!
//! Siblings are ordered by the sorted column, comparing what each has under it
//! as well as itself, whether it stands open or closed: opening a branch to
//! look inside never moves it.
//!
//! Which branches start open is chosen so the rows worth reading are in sight
//! without a click: in **Tree**, a process opens when something it started
//! belongs to another application — the service managers and launchers whose
//! children are what the person runs — and an application's own branch stays
//! closed, kernel threads included. In **Apps** every application starts
//! closed. A branch the person opened or closed stays as they left it while
//! the process heading it runs.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};

use seeddesk_app_widgets::outline::{Branch, Forest};
use serde::{Deserialize, Serialize};

use crate::system::{ProcessDisk, ProcessNetwork, ProcessReading};
use crate::titles::{self, Titles};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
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
}

/// What a row stands for, which is what a press, the selection and every
/// action on the row go by. An application's own row carries the number of the
/// process heading it, and that process has a row as well: the two are never
/// the same row.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RowId {
    Process(i32),
    /// An application of several processes, by the process heading it.
    App(i32),
}

/// What an application's own row says besides its totals.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AppRow {
    pub processes: usize,
    /// Whether every process of it is the same account's, in the same state,
    /// or of the same niceness. A row leaves out what its processes differ in.
    pub one_user: bool,
    pub one_state: bool,
    pub one_nice: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shape {
    pub depth: usize,
    pub branch: Branch,
    /// Whether it is in the list only because a process the filter matches
    /// stands under it.
    pub context: bool,
    /// Set where the row is an application of several processes rather than
    /// one process.
    pub app: Option<AppRow>,
}

impl Shape {
    pub const FLAT: Self = Self {
        depth: 0,
        branch: Branch::Leaf,
        context: false,
        app: None,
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
    if reading.process.kernel_thread {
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

/// The processes of one application, oldest first, and the one heading it: the
/// oldest among those standing under no other process of it.
struct Members {
    head: usize,
    all: Vec<usize>,
}

/// Every application in the list and the one each process belongs to.
fn applications(processes: &[ProcessReading]) -> (Vec<Members>, Vec<usize>) {
    let tree = parents(processes);
    let groups: Vec<Application<'_>> = processes.iter().map(application).collect();
    let age = |at: usize| (processes[at].process.start_ticks, processes[at].process.pid);
    let mut oldest_first: Vec<usize> = (0..processes.len()).collect();
    oldest_first.sort_by_key(|at| age(*at));
    let mut found: HashMap<Application<'_>, usize> = HashMap::new();
    let mut apps: Vec<Members> = Vec::new();
    let mut headed: Vec<bool> = Vec::new();
    let mut belongs = vec![0; processes.len()];
    for at in oldest_first {
        let app = *found.entry(groups[at]).or_insert_with(|| {
            apps.push(Members {
                head: at,
                all: Vec::new(),
            });
            headed.push(false);
            apps.len() - 1
        });
        let topmost = tree[at].is_none_or(|parent| groups[parent] != groups[at]);
        if topmost && !headed[app] {
            apps[app].head = at;
            headed[app] = true;
        }
        apps[app].all.push(at);
        belongs[at] = app;
    }
    (apps, belongs)
}

pub struct Arranged {
    pub rows: Vec<ProcessReading>,
    pub shapes: Vec<Shape>,
}

/// `matches` is asked of each process with the title of the application it
/// belongs to, where the arrangement shows one.
pub fn arrange(
    arrangement: Arrangement,
    processes: &[ProcessReading],
    filtering: bool,
    matches: impl Fn(&ProcessReading, Option<&str>) -> bool,
    opened: &Opened,
    titles: &Titles,
    compare: impl Fn(&ProcessReading, &ProcessReading) -> Ordering,
) -> Arranged {
    match arrangement {
        Arrangement::List => {
            let mut rows: Vec<ProcessReading> = processes
                .iter()
                .filter(|reading| !filtering || matches(reading, None))
                .cloned()
                .collect();
            rows.sort_by(|left, right| compare(left, right));
            let shapes = vec![Shape::FLAT; rows.len()];
            Arranged { rows, shapes }
        }
        Arrangement::Tree => arrange_tree(processes, filtering, matches, opened, compare),
        Arrangement::Apps => arrange_apps(processes, filtering, matches, opened, titles, compare),
    }
}

fn arrange_tree(
    processes: &[ProcessReading],
    filtering: bool,
    matches: impl Fn(&ProcessReading, Option<&str>) -> bool,
    opened: &Opened,
    compare: impl Fn(&ProcessReading, &ProcessReading) -> Ordering,
) -> Arranged {
    let links = parents(processes);
    let forest = Forest::new(processes.len(), |index| links[index]);
    let matched: Vec<bool> = processes
        .iter()
        .map(|reading| !filtering || matches(reading, None))
        .collect();
    let mut wanted = matched.clone();
    // Whether anything under each process belongs to another application.
    let groups: Vec<Application<'_>> = processes.iter().map(application).collect();
    let mut crosses = vec![false; processes.len()];
    let mut totals: Vec<Totals> = processes.iter().map(Totals::of).collect();
    for at in forest.bottom_up() {
        if let Some(parent) = forest.parent(at) {
            wanted[parent] |= wanted[at];
            crosses[parent] |= crosses[at] || groups[at] != groups[parent];
            let branch = totals[at];
            totals[parent].add(&branch);
        }
    }
    let whole: Vec<ProcessReading> = processes
        .iter()
        .zip(&totals)
        .map(|(reading, totals)| totals.over(reading))
        .collect();
    let placed = forest.rows(
        |index| wanted[index],
        |index| {
            // A filtered list shows every match where it stands.
            filtering
                || opened
                    .get(Arrangement::Tree, identity(&processes[index]))
                    .unwrap_or(crosses[index])
        },
        |left, right| compare(&whole[left], &whole[right]),
    );
    let mut whole: Vec<Option<ProcessReading>> = whole.into_iter().map(Some).collect();
    placed
        .iter()
        .filter_map(|row| {
            let reading = match row.branch {
                Branch::Closed { .. } => whole[row.item].take()?,
                Branch::Open | Branch::Leaf => processes[row.item].clone(),
            };
            Some((reading, shape(row, filtering, !matched[row.item], None)))
        })
        .collect()
}

fn arrange_apps(
    processes: &[ProcessReading],
    filtering: bool,
    matches: impl Fn(&ProcessReading, Option<&str>) -> bool,
    opened: &Opened,
    titles: &Titles,
    compare: impl Fn(&ProcessReading, &ProcessReading) -> Ordering,
) -> Arranged {
    let (apps, belongs) = applications(processes);
    let named: Vec<Option<(usize, &str)>> = apps
        .iter()
        .map(|app| {
            app.all
                .iter()
                .find_map(|at| Some((*at, titles::of_process(titles, &processes[*at].process)?)))
        })
        .collect();
    // An application of several processes is an item of its own, after every
    // process.
    let several: Vec<usize> = (0..apps.len())
        .filter(|app| apps[*app].all.len() > 1)
        .collect();
    let mut item_of_app = vec![None; apps.len()];
    let mut items: Vec<(ProcessReading, Option<AppRow>)> = processes
        .iter()
        .enumerate()
        .map(|(at, reading)| {
            let mut reading = reading.clone();
            let app = belongs[at];
            if let Some((_, title)) = named[app].filter(|_| apps[app].all.len() == 1) {
                title.clone_into(&mut reading.process.name);
            }
            (reading, None)
        })
        .collect();
    for app in &several {
        item_of_app[*app] = Some(items.len());
        items.push(app_row(processes, &apps[*app], named[*app]));
    }
    let matched: Vec<bool> = processes
        .iter()
        .enumerate()
        .map(|(at, reading)| {
            !filtering || matches(reading, named[belongs[at]].map(|(_, title)| title))
        })
        .collect();
    let forest = Forest::new(items.len(), |item| {
        belongs.get(item).and_then(|app| item_of_app[*app])
    });
    let placed = forest.rows(
        |item| match matched.get(item) {
            Some(matched) => *matched,
            None => forest.children(item).iter().any(|child| matched[*child]),
        },
        |item| {
            filtering
                || opened
                    .get(Arrangement::Apps, identity(&items[item].0))
                    .unwrap_or(false)
        },
        |left, right| compare(&items[left].0, &items[right].0),
    );
    let mut items: Vec<_> = items.into_iter().map(Some).collect();
    placed
        .iter()
        .filter_map(|row| {
            let (reading, app) = items[row.item].take()?;
            // Filtering matches processes. An application's row says whose
            // the matches under it are.
            let context = filtering && app.is_some();
            Some((reading, shape(row, filtering, context, app)))
        })
        .collect()
}

/// The row of one application: its totals, under the number and the start time
/// of the process heading it, and the command line of the process it is named
/// after.
fn app_row(
    processes: &[ProcessReading],
    app: &Members,
    named: Option<(usize, &str)>,
) -> (ProcessReading, Option<AppRow>) {
    let head = &processes[app.head];
    let mut totals = Totals::default();
    for at in &app.all {
        totals.add(&Totals::of(&processes[*at]));
    }
    let mut row = totals.over(head);
    if let Some((at, title)) = named {
        title.clone_into(&mut row.process.name);
        row.process
            .command
            .clone_from(&processes[at].process.command);
    }
    let all = |same: fn(&ProcessReading, &ProcessReading) -> bool| {
        app.all.iter().all(|at| same(&processes[*at], head))
    };
    if !app.all.iter().all(|at| processes[*at].dedicated_cores) {
        row.dedicated_cores = false;
        row.dedicated_core_count = None;
    }
    let about = AppRow {
        processes: app.all.len(),
        one_user: all(|one, other| one.process.user == other.process.user),
        one_state: all(|one, other| one.process.state == other.process.state),
        one_nice: all(|one, other| one.process.nice == other.process.nice),
    };
    (row, Some(about))
}

fn shape(
    row: &seeddesk_app_widgets::outline::Row,
    filtering: bool,
    context: bool,
    app: Option<AppRow>,
) -> Shape {
    Shape {
        depth: row.depth,
        // A filtered list shows each match where it stands, so it has no
        // branch to open or close.
        branch: if filtering { Branch::Leaf } else { row.branch },
        context,
        app,
    }
}

impl FromIterator<(ProcessReading, Shape)> for Arranged {
    fn from_iter<T: IntoIterator<Item = (ProcessReading, Shape)>>(rows: T) -> Self {
        let (rows, shapes) = rows.into_iter().unzip();
        Self { rows, shapes }
    }
}

fn place(processes: &[ProcessReading], process: Identity) -> Option<usize> {
    processes
        .iter()
        .position(|reading| identity(reading) == process)
}

/// The process `process` and everything it started, it first and each process
/// before those under it; nothing when it is not listed. It is the same branch
/// however the list is arranged.
pub fn branch(processes: &[ProcessReading], process: Identity) -> Option<Vec<Identity>> {
    let index = place(processes, process)?;
    let links = parents(processes);
    let forest = Forest::new(processes.len(), |index| links[index]);
    Some(
        std::iter::once(index)
            .chain(forest.descendants(index))
            .map(|at| identity(&processes[at]))
            .collect(),
    )
}

/// Every process of the application `process` belongs to, oldest first, so a
/// process comes before those it started.
pub fn members(processes: &[ProcessReading], process: Identity) -> Vec<Identity> {
    let Some(index) = place(processes, process) else {
        return Vec::new();
    };
    let (apps, belongs) = applications(processes);
    apps[belongs[index]]
        .all
        .iter()
        .map(|at| identity(&processes[*at]))
        .collect()
}

/// The branches `process` stands in under `arrangement`, nearest first, each
/// by the process heading it.
pub fn ancestors(
    arrangement: Arrangement,
    processes: &[ProcessReading],
    process: Identity,
) -> Vec<Identity> {
    let Some(index) = place(processes, process) else {
        return Vec::new();
    };
    match arrangement {
        Arrangement::List => Vec::new(),
        Arrangement::Tree => {
            let links = parents(processes);
            Forest::new(processes.len(), |index| links[index])
                .ancestors(index)
                .map(|at| identity(&processes[at]))
                .collect()
        }
        Arrangement::Apps => {
            let (apps, belongs) = applications(processes);
            let app = &apps[belongs[index]];
            (app.all.len() > 1)
                .then(|| identity(&processes[app.head]))
                .into_iter()
                .collect()
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Totals {
    load: Option<f64>,
    gpu: Option<f64>,
    vram: Option<u64>,
    memory: u64,
    threads: u32,
    cpu_ticks: u64,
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
            cpu_ticks: reading.process.cpu_ticks,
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
        self.cpu_ticks = self.cpu_ticks.saturating_add(other.cpu_ticks);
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

    /// `reading` with these figures in place of its own.
    fn over(&self, reading: &ProcessReading) -> ProcessReading {
        let mut shown = reading.clone();
        shown.load = self.load;
        shown.gpu = self.gpu;
        shown.vram = self.vram;
        shown.process.memory = self.memory;
        shown.process.threads = self.threads;
        shown.process.cpu_ticks = self.cpu_ticks;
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
        reading.process.kernel_thread = true;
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
            |reading, title| {
                filter.is_some_and(|name| reading.process.name == name || title == Some(name))
            },
            opened,
            &titles::titles(&[("browser", "Brave Browser")]),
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
    fn an_opened_branch_orders_its_children_by_everything_under_them() {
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
        assert_eq!(apps.shapes[0].branch, Branch::Closed { hidden: 4 });
        assert_eq!(apps.shapes[0].app.map(|app| app.processes), Some(4));
        assert_eq!(
            apps.shapes[2].branch,
            Branch::Leaf,
            "systemd is alone in its group"
        );
        assert_eq!(apps.shapes[2].app, None, "and its row is the process");
        let mut opened = Opened::default();
        opened.set(Arrangement::Apps, (200, 10), true);
        let open = arranged(Arrangement::Apps, &machine, None, &opened);
        // The app stays where it stood, with its totals, and every process of
        // it stands under it, the one heading it too, in the order of the
        // figures their rows show.
        assert_eq!(
            &rows(&open)[..6],
            [(200, 0), (201, 1), (200, 1), (202, 1), (203, 1), (300, 0)]
        );
        assert_eq!(open.rows[0].process.memory, 3_600);
        assert_eq!(open.rows[0].load, apps.rows[0].load);
        assert_eq!(open.rows[2].process.memory, 1_000, "the head's own");
        assert!(open.shapes[1..5].iter().all(|shape| shape.app.is_none()));
        let under: u64 = open.rows[1..5].iter().map(|row| row.process.memory).sum();
        assert_eq!(under, open.rows[0].process.memory, "nothing counts twice");
    }

    #[test]
    fn opening_a_branch_never_moves_it_whatever_it_is_sorted_by() {
        let by_memory = |left: &ProcessReading, right: &ProcessReading| {
            right
                .process
                .memory
                .cmp(&left.process.memory)
                .then_with(|| left.process.pid.cmp(&right.process.pid))
        };
        // The browser's own process is the idlest and smallest of all, and
        // only what it started makes it the busiest.
        let mut processes = machine();
        for reading in &mut processes {
            if reading.process.pid == 200 {
                reading.load = Some(0.0);
                reading.process.memory = 1;
            }
            if reading.process.pid == 300 {
                reading.load = Some(0.15);
                reading.process.memory = 900;
            }
        }
        let place = |arranged: &Arranged| {
            arranged
                .rows
                .iter()
                .position(|row| row.process.pid == 200)
                .expect("the browser")
        };
        for arrangement in [Arrangement::Tree, Arrangement::Apps] {
            for order in [&by_load as &dyn Fn(&_, &_) -> Ordering, &by_memory] {
                let arranged = |opened: &Opened| {
                    arrange(
                        arrangement,
                        &processes,
                        false,
                        |_, _| true,
                        opened,
                        &Titles::default(),
                        order,
                    )
                };
                let closed = arranged(&Opened::default());
                let mut opened = Opened::default();
                opened.set(arrangement, (200, 10), true);
                let open = arranged(&opened);
                assert!(open.rows.len() > closed.rows.len());
                assert_eq!(place(&open), place(&closed), "{arrangement:?}");
                assert_eq!(
                    open.rows[..place(&open)],
                    closed.rows[..place(&closed)],
                    "nothing above it moves either"
                );
            }
        }
    }

    #[test]
    fn an_app_is_called_by_its_title_and_matches_by_it() {
        let mut processes = machine();
        // SeedDesk starts an app under a helper of its own, which heads it.
        for reading in &mut processes {
            if reading.process.pid == 201 {
                reading.process.name = "app-browser".into();
                reading.process.command = "/apps/app-browser --new".into();
            }
        }
        let apps = arranged(Arrangement::Apps, &processes, None, &Opened::default());
        assert_eq!(apps.rows[0].process.name, "Brave Browser");
        assert_eq!(apps.rows[0].process.command, "/apps/app-browser --new");
        assert_eq!(
            apps.rows[1].process.name, "seedterm",
            "one the catalog does not list keeps the name of the process heading it"
        );
        let found = arranged(
            Arrangement::Apps,
            &processes,
            Some("Brave Browser"),
            &Opened::default(),
        );
        assert_eq!(found.rows.len(), 5, "the app and its four processes");
        assert!(found.shapes[0].context, "its own row is no match");
        assert!(found.shapes[1..].iter().all(|shape| !shape.context));
        let found = arranged(
            Arrangement::Apps,
            &processes,
            Some("app-browser"),
            &Opened::default(),
        );
        assert_eq!(rows(&found), [(200, 0), (201, 1)]);
        assert_eq!(
            found.rows[0].process.memory, 3_600,
            "the app's row is the whole app's however little of it is listed"
        );

        processes.retain(|reading| !matches!(reading.process.pid, 200 | 202 | 203));
        let alone = arranged(Arrangement::Apps, &processes, None, &Opened::default());
        assert_eq!(rows(&alone)[0], (201, 0));
        assert_eq!(alone.rows[0].process.name, "Brave Browser");
        assert_eq!(alone.shapes[0].app, None);
    }

    #[test]
    fn an_app_leaves_out_what_its_processes_differ_in() {
        let mut processes = machine();
        let about = |processes: &[ProcessReading]| {
            arranged(Arrangement::Apps, processes, None, &Opened::default()).shapes[0]
                .app
                .expect("the browser")
        };
        let same = about(&processes);
        assert!(same.one_user && same.one_state && same.one_nice);
        processes[5].process.nice = 10;
        processes[6].process.state = crate::system::State::Stopped;
        processes[7].process.user = "another".into();
        let mixed = about(&processes);
        assert!(!mixed.one_user && !mixed.one_state && !mixed.one_nice);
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
            branch(&machine, (200, 10)).unwrap(),
            [(200, 10), (201, 11), (203, 13), (202, 12)]
        );
        assert_eq!(branch(&machine, (301, 21)).unwrap(), [(301, 21)]);
        assert_eq!(branch(&machine, (100, 99)), None);
        assert_eq!(
            members(&machine, (203, 13)),
            [(200, 10), (201, 11), (202, 12), (203, 13)],
            "an app is all of its processes, whichever is asked about"
        );
        assert_eq!(members(&machine, (100, 5)), [(100, 5)]);
        assert_eq!(members(&machine, (100, 99)), []);
        assert_eq!(
            ancestors(Arrangement::Tree, &machine, (203, 13)),
            [(201, 11), (200, 10), (100, 5), (1, 1)]
        );
        assert_eq!(
            ancestors(Arrangement::Apps, &machine, (200, 10)),
            [(200, 10)],
            "the process heading an app stands under the app's row"
        );
        assert_eq!(ancestors(Arrangement::Apps, &machine, (100, 5)), []);
    }
}
