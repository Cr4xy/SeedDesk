use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rustix::fs::inotify::{ReadFlags, WatchFlags};
use rustix::io::Errno;

use super::testing::{opened_within, watcher};
use super::{bounded, Change, Kernel, Raw, Role, State, Watched, What, MOST_CHANGES};

#[derive(Default)]
struct Fake {
    directories: BTreeSet<PathBuf>,
    files: BTreeSet<PathBuf>,
    watches: BTreeMap<PathBuf, i32>,
    next: i32,
    identities: BTreeMap<PathBuf, u64>,
    inode_watches: BTreeMap<u64, i32>,
    masks: BTreeMap<i32, WatchFlags>,
    links: BTreeMap<PathBuf, PathBuf>,
    next_identity: u64,
    added: usize,
    removed: Vec<i32>,
}

impl Fake {
    fn with(directories: &[&str], files: &[&str]) -> Self {
        Self {
            directories: directories.iter().map(PathBuf::from).collect(),
            files: files.iter().map(PathBuf::from).collect(),
            next: 1,
            ..Self::default()
        }
    }

    fn actual(&self, path: &Path) -> PathBuf {
        let mut parts: std::collections::VecDeque<_> = path
            .components()
            .map(|p| p.as_os_str().to_owned())
            .collect();
        let mut resolved = PathBuf::from("/");
        let mut links = 0;
        while let Some(part) = parts.pop_front() {
            if part == "/" {
                resolved = PathBuf::from("/");
            } else if part == ".." {
                resolved.pop();
            } else if part != "." {
                let next = resolved.join(part);
                if let Some(target) = self.links.get(&next) {
                    links += 1;
                    assert!(links <= 40);
                    for part in target.components().rev() {
                        parts.push_front(part.as_os_str().to_owned());
                    }
                } else {
                    resolved = next;
                }
            }
        }
        resolved
    }

    fn rename(&mut self, from: &str, to: &str) {
        let from = Path::new(from);
        let to = Path::new(to);
        let moved = |path: &Path| {
            path.strip_prefix(from)
                .ok()
                .map(|suffix| to.join(suffix))
                .unwrap_or_else(|| path.to_owned())
        };
        self.directories = self.directories.iter().map(|p| moved(p)).collect();
        self.files = self.files.iter().map(|p| moved(p)).collect();
        self.identities = self
            .identities
            .iter()
            .map(|(p, id)| (moved(p), *id))
            .collect();
        self.watches = self.watches.iter().map(|(p, wd)| (moved(p), *wd)).collect();
    }

    fn wd(&self, path: &str) -> i32 {
        *self
            .watches
            .get(Path::new(path))
            .unwrap_or_else(|| panic!("{path} is not watched"))
    }

    fn watched(&self) -> Vec<&Path> {
        self.watches.keys().map(PathBuf::as_path).collect()
    }
}

impl Kernel for Fake {
    fn add(&mut self, path: &Path, mask: WatchFlags) -> rustix::io::Result<i32> {
        let actual = if mask.contains(WatchFlags::DONT_FOLLOW) {
            path.to_owned()
        } else {
            self.actual(path)
        };
        if mask.contains(WatchFlags::ONLYDIR) && self.files.contains(&actual) {
            return Err(Errno::NOTDIR);
        }
        if !self.directories.contains(&actual) && !self.links.contains_key(&actual) {
            return Err(Errno::NOENT);
        }
        self.added += 1;
        let inode = *self.identities.entry(actual).or_insert_with(|| {
            self.next_identity += 1;
            self.next_identity
        });
        let wd = *self.inode_watches.entry(inode).or_insert_with(|| {
            let wd = self.next;
            self.next += 1;
            wd
        });
        self.watches.insert(path.to_path_buf(), wd);
        let flags = mask.difference(WatchFlags::MASK_ADD);
        if mask.contains(WatchFlags::MASK_ADD) {
            self.masks
                .entry(wd)
                .and_modify(|m| *m = m.union(flags))
                .or_insert(flags);
        } else {
            self.masks.insert(wd, flags);
        }
        Ok(wd)
    }

    fn is_directory(&self, path: &Path) -> rustix::io::Result<bool> {
        let actual = self.actual(path);
        if self.directories.contains(&actual) {
            Ok(true)
        } else if self.files.contains(&actual) {
            Ok(false)
        } else {
            Err(Errno::NOENT)
        }
    }
    fn link(&self, path: &Path) -> rustix::io::Result<Option<PathBuf>> {
        Ok(self.links.get(path).cloned())
    }

    fn remove(&mut self, wd: i32) {
        self.watches.retain(|_, watched| *watched != wd);
        self.inode_watches.retain(|_, watched| *watched != wd);
        self.masks.remove(&wd);
        self.removed.push(wd);
    }

    fn exists(&self, path: &Path) -> bool {
        let actual = self.actual(path);
        self.links.contains_key(path)
            || self.directories.contains(&actual)
            || self.files.contains(&actual)
    }
}

fn raw(wd: i32, flags: ReadFlags, name: Option<&str>) -> Raw {
    Raw {
        wd,
        flags,
        cookie: 0,
        name: name.map(OsString::from),
    }
}

fn moved(wd: i32, flags: ReadFlags, cookie: u32, name: &str) -> Raw {
    Raw {
        wd,
        flags,
        cookie,
        name: Some(name.into()),
    }
}

fn read(state: &mut State, kernel: &mut Fake, batch: Vec<Raw>) -> Vec<Change> {
    let mut out = Vec::new();
    state.absorb(kernel, batch, &mut out);
    state.settle(kernel, &mut out);
    bounded(out)
}

fn whats(changes: &[Change]) -> Vec<What> {
    changes.iter().map(|change| change.what.clone()).collect()
}

fn name(text: &str) -> OsString {
    OsString::from(text)
}

#[test]
fn a_directory_says_what_appears_in_it_is_written_renamed_and_leaves() {
    let mut kernel = Fake::with(&["/", "/home", "/home/somebody"], &[]);
    let mut state = State::default();
    let folder = state
        .add(&mut kernel, Path::new("/home/somebody"), true)
        .expect("follow the folder");
    assert!(state.follows(folder));
    assert!(state.present(folder), "the folder is there");
    let wd = kernel.wd("/home/somebody");
    let changes = read(
        &mut state,
        &mut kernel,
        vec![
            raw(wd, ReadFlags::CREATE, Some("notes.txt")),
            raw(wd, ReadFlags::CLOSE_WRITE, Some("notes.txt")),
            moved(wd, ReadFlags::MOVED_FROM, 7, "notes.txt"),
            moved(wd, ReadFlags::MOVED_TO, 7, "plans.txt"),
            raw(wd, ReadFlags::ATTRIB, Some("plans.txt")),
            raw(wd, ReadFlags::DELETE, Some("plans.txt")),
        ],
    );
    assert!(changes.iter().all(|change| change.watched == folder));
    assert_eq!(
        whats(&changes),
        vec![
            What::Added(name("notes.txt")),
            What::Changed(name("notes.txt")),
            What::Renamed {
                from: name("notes.txt"),
                to: name("plans.txt"),
            },
            What::Changed(name("plans.txt")),
            What::Removed(name("plans.txt")),
        ]
    );
}

#[test]
fn something_moved_out_or_in_across_folders_leaves_one_and_arrives_in_the_other() {
    let mut kernel = Fake::with(&["/", "/a", "/b"], &[]);
    let mut state = State::default();
    let a = state
        .add(&mut kernel, Path::new("/a"), true)
        .expect("follow a");
    let b = state
        .add(&mut kernel, Path::new("/b"), true)
        .expect("follow b");
    let (wd_a, wd_b) = (kernel.wd("/a"), kernel.wd("/b"));
    let changes = read(
        &mut state,
        &mut kernel,
        vec![
            moved(wd_a, ReadFlags::MOVED_FROM, 9, "photo.png"),
            moved(wd_b, ReadFlags::MOVED_TO, 9, "photo.png"),
        ],
    );
    assert_eq!(
        changes,
        vec![
            Change {
                watched: a,
                what: What::Removed(name("photo.png")),
            },
            Change {
                watched: b,
                what: What::Added(name("photo.png")),
            },
        ]
    );
    // The first half of a rename whose second half went to a folder nobody
    // follows is still a departure, said once the read is over.
    let changes = read(
        &mut state,
        &mut kernel,
        vec![moved(wd_a, ReadFlags::MOVED_FROM, 11, "draft.txt")],
    );
    assert_eq!(
        changes,
        vec![Change {
            watched: a,
            what: What::Removed(name("draft.txt")),
        }]
    );
}

#[test]
fn a_file_is_followed_through_its_folder_and_an_atomic_save_is_a_modification() {
    let mut kernel = Fake::with(&["/", "/state"], &["/state/settings.json"]);
    let mut state = State::default();
    let settings = state
        .add(&mut kernel, Path::new("/state/settings.json"), false)
        .expect("follow the settings");
    assert!(state.present(settings));
    assert_eq!(kernel.watched(), vec![Path::new("/"), Path::new("/state")]);
    let wd = kernel.wd("/state");
    // What seeddesk-atomic-file does: a sibling written whole and renamed
    // over the file. Only the last step is about the file.
    let changes = read(
        &mut state,
        &mut kernel,
        vec![
            raw(wd, ReadFlags::CREATE, Some(".seeddesk-atomic.12.0.partial")),
            raw(
                wd,
                ReadFlags::CLOSE_WRITE,
                Some(".seeddesk-atomic.12.0.partial"),
            ),
            moved(
                wd,
                ReadFlags::MOVED_FROM,
                4,
                ".seeddesk-atomic.12.0.partial",
            ),
            moved(wd, ReadFlags::MOVED_TO, 4, "settings.json"),
            raw(wd, ReadFlags::CREATE, Some("unrelated.json")),
        ],
    );
    assert_eq!(
        changes,
        vec![Change {
            watched: settings,
            what: What::Modified,
        }]
    );
    let changes = read(
        &mut state,
        &mut kernel,
        vec![raw(wd, ReadFlags::DELETE, Some("settings.json"))],
    );
    assert_eq!(whats(&changes), vec![What::Vanished]);
    assert!(!state.present(settings));
    let changes = read(
        &mut state,
        &mut kernel,
        vec![
            raw(wd, ReadFlags::CREATE, Some("settings.json")),
            raw(wd, ReadFlags::CLOSE_WRITE, Some("settings.json")),
        ],
    );
    assert_eq!(whats(&changes), vec![What::Appeared, What::Modified]);
}

#[test]
fn a_path_whose_folders_do_not_exist_yet_is_followed_from_the_nearest_one_above() {
    let mut kernel = Fake::with(&["/", "/run"], &[]);
    let mut state = State::default();
    let socket = state
        .add(&mut kernel, Path::new("/run/user/1000/pulse/native"), false)
        .expect("follow a socket nothing has made yet");
    assert!(state.follows(socket), "the nearest folder above follows it");
    assert!(!state.present(socket));
    assert_eq!(kernel.watched(), vec![Path::new("/"), Path::new("/run")]);
    assert_eq!(
        state.role(socket).map(|(_, role)| role),
        Some(Role::Above(name("user")))
    );

    let run = kernel.wd("/run");
    assert!(read(
        &mut state,
        &mut kernel,
        vec![raw(run, ReadFlags::CREATE, Some("lock"))]
    )
    .is_empty());

    // The session's runtime folder appears whole, socket and all, before the
    // watcher reads about the first step: it moves straight down to the
    // socket's folder and finds the socket there.
    for directory in ["/run/user", "/run/user/1000", "/run/user/1000/pulse"] {
        kernel.directories.insert(directory.into());
    }
    kernel.files.insert("/run/user/1000/pulse/native".into());
    let changes = read(
        &mut state,
        &mut kernel,
        vec![raw(run, ReadFlags::CREATE | ReadFlags::ISDIR, Some("user"))],
    );
    assert_eq!(whats(&changes), vec![What::Appeared]);
    assert!(state.present(socket));
    assert_eq!(
        kernel.watched(),
        vec![
            Path::new("/"),
            Path::new("/run"),
            Path::new("/run/user"),
            Path::new("/run/user/1000"),
            Path::new("/run/user/1000/pulse")
        ]
    );
    assert!(
        kernel.removed.contains(&run),
        "the old content attachment was retired before guards were rebuilt"
    );
}

#[test]
fn a_followed_folder_that_goes_is_followed_until_it_comes_back() {
    let mut kernel = Fake::with(&["/", "/media", "/media/stick"], &[]);
    let mut state = State::default();
    let stick = state
        .add(&mut kernel, Path::new("/media/stick"), true)
        .expect("follow the stick");
    let wd = kernel.wd("/media/stick");
    kernel.directories.remove(Path::new("/media/stick"));
    let changes = read(
        &mut state,
        &mut kernel,
        vec![
            raw(wd, ReadFlags::UNMOUNT, None),
            raw(wd, ReadFlags::IGNORED, None),
        ],
    );
    assert_eq!(whats(&changes), vec![What::Vanished]);
    assert!(state.follows(stick), "it is followed from above now");
    assert!(!state.present(stick));
    assert_eq!(kernel.watched(), vec![Path::new("/"), Path::new("/media")]);

    kernel.directories.insert("/media/stick".into());
    let media = kernel.wd("/media");
    let changes = read(
        &mut state,
        &mut kernel,
        vec![raw(
            media,
            ReadFlags::CREATE | ReadFlags::ISDIR,
            Some("stick"),
        )],
    );
    assert_eq!(whats(&changes), vec![What::Appeared]);
    assert!(state.present(stick));
    assert_eq!(
        kernel.watched(),
        vec![
            Path::new("/"),
            Path::new("/media"),
            Path::new("/media/stick")
        ]
    );

    // A folder renamed away is followed by the path it was asked about, not
    // under the name it was moved to.
    let wd = kernel.wd("/media/stick");
    kernel.directories.remove(Path::new("/media/stick"));
    kernel.directories.insert("/media/old-stick".into());
    let changes = read(
        &mut state,
        &mut kernel,
        vec![raw(wd, ReadFlags::MOVE_SELF, None)],
    );
    assert_eq!(whats(&changes), vec![What::Vanished]);
    assert!(kernel.removed.contains(&wd), "the renamed folder is let go");
}

#[test]
fn a_replacement_already_present_when_its_loss_is_read_invalidates_every_present_user() {
    for loss in [ReadFlags::MOVE_SELF, ReadFlags::DELETE_SELF] {
        let mut kernel = Fake::with(&["/", "/state"], &["/state/settings.json"]);
        let mut state = State::default();
        let folder = state.add(&mut kernel, Path::new("/state"), true).unwrap();
        let other = state.add(&mut kernel, Path::new("/state"), true).unwrap();
        let file = state
            .add(&mut kernel, Path::new("/state/settings.json"), false)
            .unwrap();
        let absent = state
            .add(&mut kernel, Path::new("/state/absent.json"), false)
            .unwrap();
        let old_wd = kernel.wd("/state");
        // The path names the replacement already; only the old inode's loss
        // announcement remains to be read.
        let changes = read(
            &mut state,
            &mut kernel,
            vec![
                raw(old_wd, loss, None),
                raw(old_wd, ReadFlags::IGNORED, None),
            ],
        );
        assert_eq!(
            changes,
            [folder, other, file].map(|watched| Change {
                watched,
                what: What::Overflowed
            }),
            "{loss:?}"
        );
        for watched in [folder, other, file, absent] {
            assert!(state.follows(watched));
        }
        assert!(!state.present(absent));
        let new_wd = kernel.wd("/state");
        assert_ne!(new_wd, old_wd);
        let changes = read(
            &mut state,
            &mut kernel,
            vec![raw(new_wd, ReadFlags::CREATE, Some("new.txt"))],
        );
        assert_eq!(
            changes,
            [folder, other].map(|watched| Change {
                watched,
                what: What::Added(name("new.txt"))
            })
        );
    }
}

#[test]
fn two_things_in_one_folder_share_its_watch_and_forgetting_one_keeps_the_other() {
    let mut kernel = Fake::with(&["/", "/state"], &["/state/a.json", "/state/b.json"]);
    let mut state = State::default();
    let folder = state
        .add(&mut kernel, Path::new("/state"), true)
        .expect("folder");
    let a = state
        .add(&mut kernel, Path::new("/state/a.json"), false)
        .expect("a");
    let b = state
        .add(&mut kernel, Path::new("/state/b.json"), false)
        .expect("b");
    assert_eq!(kernel.watched(), vec![Path::new("/"), Path::new("/state")]);
    let wd = kernel.wd("/state");
    let changes = read(
        &mut state,
        &mut kernel,
        vec![raw(wd, ReadFlags::CLOSE_WRITE, Some("a.json"))],
    );
    assert_eq!(
        changes,
        vec![
            Change {
                watched: folder,
                what: What::Changed(name("a.json")),
            },
            Change {
                watched: a,
                what: What::Modified,
            },
        ]
    );
    state.forget(&mut kernel, folder);
    state.forget(&mut kernel, a);
    assert!(kernel.removed.is_empty(), "b still needs the watch");
    let changes = read(
        &mut state,
        &mut kernel,
        vec![raw(wd, ReadFlags::DELETE, Some("b.json"))],
    );
    assert_eq!(
        changes,
        vec![Change {
            watched: b,
            what: What::Vanished,
        }]
    );
    state.forget(&mut kernel, b);
    assert!(
        kernel.removed.contains(&wd),
        "the last one gives the content watch back"
    );
    assert!(kernel.watches.is_empty(), "every guard is also released");
    assert!(state.watches.is_empty());
}

#[test]
fn an_overflowing_queue_asks_for_everything_to_be_read_again() {
    let mut kernel = Fake::with(&["/", "/a", "/b"], &["/b/file"]);
    let mut state = State::default();
    let a = state.add(&mut kernel, Path::new("/a"), true).expect("a");
    let file = state
        .add(&mut kernel, Path::new("/b/file"), false)
        .expect("file");
    let wd = kernel.wd("/a");
    let changes = read(
        &mut state,
        &mut kernel,
        vec![
            raw(wd, ReadFlags::CREATE, Some("x")),
            raw(-1, ReadFlags::QUEUE_OVERFLOW, None),
        ],
    );
    let mut told: Vec<Watched> = changes.iter().map(|change| change.watched).collect();
    told.sort();
    assert_eq!(told, vec![a, file]);
    assert!(whats(&changes).iter().all(|what| *what == What::Overflowed));
}

#[test]
fn a_burst_larger_than_the_bound_is_one_request_to_read_again() {
    let busy = Watched(1);
    let quiet = Watched(2);
    let mut burst: Vec<Change> = (0..=MOST_CHANGES)
        .map(|index| Change {
            watched: busy,
            what: What::Added(format!("file-{index}").into()),
        })
        .collect();
    burst.insert(
        3,
        Change {
            watched: quiet,
            what: What::Modified,
        },
    );
    burst.push(Change {
        watched: quiet,
        what: What::Modified,
    });
    burst.push(Change {
        watched: quiet,
        what: What::Modified,
    });
    let answered = bounded(burst);
    assert_eq!(
        answered,
        vec![
            Change {
                watched: busy,
                what: What::Overflowed,
            },
            Change {
                watched: quiet,
                what: What::Modified,
            },
        ],
        "a quiet target keeps its changes, and one said again at once is said once"
    );
    let exactly: Vec<Change> = (0..MOST_CHANGES)
        .map(|index| Change {
            watched: busy,
            what: What::Removed(format!("file-{index}").into()),
        })
        .collect();
    assert_eq!(
        bounded(exactly.clone()),
        exactly,
        "the bound itself is kept"
    );
}

#[test]
fn a_folder_nothing_may_read_is_refused_rather_than_followed_from_above() {
    struct Refusing;
    impl Kernel for Refusing {
        fn add(&mut self, _: &Path, _: WatchFlags) -> rustix::io::Result<i32> {
            Err(Errno::ACCESS)
        }
        fn is_directory(&self, _: &Path) -> rustix::io::Result<bool> {
            Ok(true)
        }
        fn link(&self, _: &Path) -> rustix::io::Result<Option<PathBuf>> {
            Ok(None)
        }
        fn remove(&mut self, _: i32) {}
        fn exists(&self, _: &Path) -> bool {
            true
        }
    }
    let mut state = State::default();
    let refused = state.add(&mut Refusing, Path::new("/root/secret"), true);
    assert_eq!(
        refused.map_err(|error| error.raw_os_error()),
        Err(Some(Errno::ACCESS.raw_os_error()))
    );
    assert!(state.targets.is_empty(), "nothing is left half-followed");
}

#[test]
fn a_file_path_needs_a_name() {
    let watcher = watcher();
    for path in ["/", "/tmp/.."] {
        assert_eq!(
            watcher.file(path).map_err(|error| error.kind()),
            Err(std::io::ErrorKind::InvalidInput),
            "{path}"
        );
    }
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        Self(crate::test_scratch_directory("watch", name))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        crate::remove_test_scratch(&self.0);
    }
}

/// Write `contents` into `path` in place, as another program writing a file
/// does: made or opened, filled and closed, which the watcher announces as a
/// change of that entry.
fn write_in_place(path: impl AsRef<Path>, contents: &str) -> std::io::Result<()> {
    #[allow(clippy::disallowed_methods)]
    // atomic-write: exempt what is tested is a file another program writes in
    // place, and nothing reads it while it does
    fs::write(path, contents)
}

fn until(watcher: &super::Watcher, wanted: &Change) -> Vec<Change> {
    until_one(watcher, wanted, |change| change == wanted)
}

fn until_one(
    watcher: &super::Watcher,
    wanted: &impl std::fmt::Debug,
    matches: impl Fn(&Change) -> bool,
) -> Vec<Change> {
    let deadline = Instant::now() + Duration::from_secs(10);
    let bound = || deadline.checked_duration_since(Instant::now());
    let mut heard: Vec<Change> = Vec::new();
    while !heard.iter().any(&matches) {
        let changes = watcher.wait(&bound).expect("wait for changes");
        assert!(
            !changes.is_empty(),
            "{wanted:?} was not announced; heard {heard:?}"
        );
        heard.extend(changes);
    }
    heard
}

#[test]
fn the_kernel_announces_a_file_made_saved_renamed_and_removed_in_a_followed_folder() {
    let scratch = Scratch::new("kernel-folder");
    let watcher = watcher();
    let folder = watcher.directory(&scratch.0).expect("follow the folder");
    assert!(watcher.follows(folder));
    assert!(watcher.changes().expect("read").is_empty(), "nothing yet");

    let file = scratch.0.join("from-another-app.txt");
    write_in_place(&file, "first").expect("make a file");
    until(
        &watcher,
        &Change {
            watched: folder,
            what: What::Changed(name("from-another-app.txt")),
        },
    );
    seeddesk_atomic_file::write(&file, "second").expect("save it whole");
    until_one(&watcher, &"a rename onto the file", |change| {
        change.watched == folder
            && matches!(&change.what, What::Renamed { to, .. } if *to == name("from-another-app.txt"))
    });
    fs::rename(&file, scratch.0.join("renamed.txt")).expect("rename it");
    until(
        &watcher,
        &Change {
            watched: folder,
            what: What::Renamed {
                from: name("from-another-app.txt"),
                to: name("renamed.txt"),
            },
        },
    );
    fs::remove_file(scratch.0.join("renamed.txt")).expect("remove it");
    until(
        &watcher,
        &Change {
            watched: folder,
            what: What::Removed(name("renamed.txt")),
        },
    );
}

#[test]
fn the_kernel_announces_a_followed_file_saved_whole_and_its_folder_made_late() {
    let scratch = Scratch::new("kernel-file");
    let watcher = watcher();
    let path = scratch.0.join("not").join("yet").join("settings.json");
    let settings = watcher.file(&path).expect("follow the settings");
    assert!(watcher.follows(settings));
    assert!(!watcher.present(settings));

    fs::create_dir_all(path.parent().expect("a folder")).expect("make the folders");
    seeddesk_atomic_file::write(&path, "{}").expect("write the settings");
    until(
        &watcher,
        &Change {
            watched: settings,
            what: What::Appeared,
        },
    );
    assert!(watcher.present(settings));
    seeddesk_atomic_file::write(&path, "{\"on\": true}").expect("save them again");
    until(
        &watcher,
        &Change {
            watched: settings,
            what: What::Modified,
        },
    );
    fs::remove_dir_all(scratch.0.join("not")).expect("remove the folders");
    until(
        &watcher,
        &Change {
            watched: settings,
            what: What::Vanished,
        },
    );
    assert!(watcher.follows(settings), "and it is still followed");
}

#[test]
fn a_followed_folder_removed_and_made_again_is_announced_both_ways() {
    let scratch = Scratch::new("kernel-gone");
    let inside = scratch.0.join("inside");
    fs::create_dir(&inside).expect("make the folder");
    let watcher = watcher();
    let folder = watcher.directory(&inside).expect("follow it");
    fs::remove_dir(&inside).expect("remove it");
    until(
        &watcher,
        &Change {
            watched: folder,
            what: What::Vanished,
        },
    );
    fs::create_dir(&inside).expect("make it again");
    until(
        &watcher,
        &Change {
            watched: folder,
            what: What::Appeared,
        },
    );
    write_in_place(inside.join("new"), "").expect("write inside it");
    until(
        &watcher,
        &Change {
            watched: folder,
            what: What::Changed(name("new")),
        },
    );
}

#[test]
fn a_forgotten_folder_says_nothing_more_and_the_others_lose_nothing() {
    let scratch = Scratch::new("kernel-forget");
    let (left, kept) = (scratch.0.join("left"), scratch.0.join("kept"));
    fs::create_dir(&left).expect("left");
    fs::create_dir(&kept).expect("kept");
    let watcher = watcher();
    let left_behind = watcher.directory(&left).expect("follow left");
    let followed = watcher.directory(&kept).expect("follow kept");
    write_in_place(left.join("a"), "").expect("change left");
    write_in_place(kept.join("b"), "").expect("change kept");
    watcher.forget(left_behind);
    assert!(!watcher.follows(left_behind));
    let heard = until(
        &watcher,
        &Change {
            watched: followed,
            what: What::Changed(name("b")),
        },
    );
    assert!(
        heard.iter().all(|change| change.watched == followed),
        "{heard:?}"
    );
}

#[test]
fn a_watcher_on_a_loop_wakes_it_with_what_changed() {
    let scratch = Scratch::new("kernel-loop");
    let watcher = watcher();
    let folder = watcher.directory(&scratch.0).expect("follow the folder");
    let mut events: calloop::EventLoop<'static, Vec<Change>> =
        calloop::EventLoop::try_new().expect("a loop");
    watcher
        .on_loop(&events.handle(), |changes, heard: &mut Vec<Change>| {
            heard.extend(changes);
        })
        .expect("put the watcher on the loop");
    write_in_place(scratch.0.join("arrived"), "").expect("write a file");
    let wanted = Change {
        watched: folder,
        what: What::Changed(name("arrived")),
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut heard = Vec::new();
    while !heard.contains(&wanted) {
        let left = deadline
            .checked_duration_since(Instant::now())
            .expect("the loop was woken with the change");
        events.dispatch(left, &mut heard).expect("dispatch");
    }
}

#[test]
fn nothing_an_app_starts_inherits_the_watchers_descriptor() {
    let watcher = watcher();
    let flags = rustix::io::fcntl_getfd(&watcher).expect("read the descriptor's flags");
    assert!(flags.contains(rustix::io::FdFlags::CLOEXEC));
}

#[test]
fn an_inotify_instance_is_waited_for_rather_than_demanded() {
    let start = Instant::now();
    let clock = std::cell::Cell::new(start);
    let mut attempts = 0;
    let opened = opened_within(
        start + Duration::from_secs(5),
        || {
            attempts += 1;
            if attempts < 3 {
                return Err(Errno::MFILE.into());
            }
            Ok(attempts)
        },
        || clock.get(),
        |duration| clock.set(clock.get() + duration),
    );
    assert_eq!(
        opened.expect("opened"),
        3,
        "a busy machine is waited out rather than failed"
    );
    assert_eq!(clock.get() - start, Duration::from_millis(100));

    let mut attempts = 0;
    let refused = opened_within(
        start + Duration::from_secs(5),
        || {
            attempts += 1;
            Err::<(), _>(Errno::ACCESS.into())
        },
        || clock.get(),
        |_| panic!("a permanent refusal must not wait"),
    );
    assert_eq!(
        refused.map_err(|error| error.raw_os_error()),
        Err(Some(Errno::ACCESS.raw_os_error()))
    );
    assert_eq!(
        attempts, 1,
        "an error waiting cannot undo is answered at once"
    );

    let mut attempts = 0;
    let exhausted = opened_within(
        clock.get(),
        || {
            attempts += 1;
            Err::<(), _>(Errno::MFILE.into())
        },
        || clock.get(),
        |_| panic!("an exhausted deadline must not wait"),
    );
    assert!(exhausted.is_err());
    assert_eq!(attempts, 1, "and the wait itself is bounded");
}

#[test]
fn ancestor_loss_releases_the_old_tree_and_follows_its_replacement() {
    for is_directory in [true, false] {
        for ancestor in ["/work/project", "/work"] {
            let mut kernel = Fake::with(
                &["/", "/work", "/work/project", "/work/project/data"],
                &["/work/project/data/document"],
            );
            let mut state = State::default();
            let target = if is_directory {
                "/work/project/data"
            } else {
                "/work/project/data/document"
            };
            let watched = state
                .add(&mut kernel, Path::new(target), is_directory)
                .unwrap();
            let old_data = kernel.wd("/work/project/data");
            let guard = kernel.wd(ancestor);
            kernel.rename(ancestor, "/old");
            let changes = read(
                &mut state,
                &mut kernel,
                vec![raw(guard, ReadFlags::MOVE_SELF, None)],
            );
            assert_eq!(whats(&changes), [What::Vanished]);
            assert!(!state.present(watched));
            assert!(state.follows(watched));
            assert!(kernel.removed.contains(&old_data));
            assert!(read(
                &mut state,
                &mut kernel,
                vec![raw(old_data, ReadFlags::CLOSE_WRITE, Some("document"))]
            )
            .is_empty());
            for directory in ["/work", "/work/project", "/work/project/data"] {
                kernel.directories.insert(directory.into());
            }
            kernel.files.insert("/work/project/data/document".into());
            let (above, name) = if ancestor == "/work" {
                ("/", "work")
            } else {
                ("/work", "project")
            };
            let wd = kernel.wd(above);
            assert_eq!(
                whats(&read(
                    &mut state,
                    &mut kernel,
                    vec![raw(wd, ReadFlags::CREATE, Some(name))]
                )),
                [What::Appeared]
            );
            assert!(state.present(watched));
            assert_ne!(kernel.wd("/work/project/data"), old_data);
        }
    }
}

#[test]
fn shared_guards_union_masks_and_shrink_when_the_content_target_is_forgotten() {
    let mut kernel = Fake::with(&["/", "/work", "/work/project", "/work/project/data"], &[]);
    let mut state = State::default();
    let data = state
        .add(&mut kernel, Path::new("/work/project/data"), true)
        .unwrap();
    let other = state
        .add(&mut kernel, Path::new("/work/project/data/document"), false)
        .unwrap();
    let wd = kernel.wd("/work");
    assert_eq!(kernel.masks[&wd], Role::Guard(false).mask());
    let work = state.add(&mut kernel, Path::new("/work"), true).unwrap();
    assert!(kernel.masks[&wd].contains(WatchFlags::CREATE | WatchFlags::CLOSE_WRITE));
    state.forget(&mut kernel, work);
    assert_eq!(kernel.masks[&wd], Role::Guard(false).mask());
    state.forget(&mut kernel, data);
    assert!(state.follows(other));
    assert!(kernel.watches.contains_key(Path::new("/work")));
    assert!(read(
        &mut state,
        &mut kernel,
        vec![raw(wd, ReadFlags::CREATE, Some("unrelated"))]
    )
    .is_empty());
}

#[test]
fn symlink_components_guard_the_link_and_the_resolved_directory_chain() {
    let mut kernel = Fake::with(
        &[
            "/",
            "/work",
            "/storage",
            "/storage/project",
            "/storage/project/data",
        ],
        &[],
    );
    kernel.links.insert(
        PathBuf::from("/work/link"),
        PathBuf::from("/storage/project"),
    );
    let mut state = State::default();
    let watched = state
        .add(&mut kernel, Path::new("/work/link/data"), true)
        .unwrap();
    let link = kernel.wd("/work/link");
    assert_eq!(kernel.masks[&link], Role::Guard(true).mask());
    assert!(kernel.watches.contains_key(Path::new("/storage")));
    let ancestor = kernel.wd("/storage/project");
    kernel.rename("/storage/project", "/storage/old");
    assert_eq!(
        whats(&read(
            &mut state,
            &mut kernel,
            vec![raw(ancestor, ReadFlags::MOVE_SELF, None)]
        )),
        [What::Vanished]
    );
    assert!(!state.present(watched));
    kernel.directories.insert("/storage/project".into());
    kernel.directories.insert("/storage/project/data".into());
    let storage = kernel.wd("/storage");
    assert_eq!(
        whats(&read(
            &mut state,
            &mut kernel,
            vec![raw(storage, ReadFlags::CREATE, Some("project"))]
        )),
        [What::Appeared]
    );
}

/// A stepped executor uses the exact foreground mailbox and owner transitions,
/// but never starts an OS thread. Tests choose when each I/O turn completes.
fn stepped_watcher() -> super::AsyncWatcher {
    fn never_on_foreground(_: &Path) -> bool {
        panic!("foreground classified a path");
    }
    let watcher = super::AsyncWatcher::with_classifier(never_on_foreground).unwrap();
    watcher.shared.mailbox().started = true;
    watcher
}

#[test]
fn pending_watch_work_leaves_foreground_requests_status_and_close_independent() {
    let watcher = stepped_watcher();
    let mut kernel = Fake::with(&["/", "/healthy"], &[]);
    let first = watcher.directory(1, "/stalled");
    let old_desired = watcher.shared.mailbox().desired.clone();
    assert_eq!(watcher.status(first), Some(super::WatchStatus::Pending));
    assert!(!watcher.follows(first));
    assert!(!watcher.present(first));
    assert!(!watcher.stopped());
    assert!(watcher.changes().armed.is_empty());
    // Navigation and independent foreground work do not need the old owner
    // turn to finish. A close can withdraw the newer request in the same way.
    watcher.forget(first);
    let second = watcher.directory(2, "/healthy");
    assert_eq!(
        kernel.added, 0,
        "no foreground operation touched the kernel"
    );
    let mut owner = super::WatchOwner::default();
    let old_ack = owner.reconcile(&mut kernel, &old_desired, |_| false);
    super::publish_owner(&watcher.shared, &owner, old_ack, Vec::new());
    assert!(
        watcher.changes().armed.is_empty(),
        "late old arm is discarded"
    );
    assert_eq!(watcher.status(first), None);
    assert_eq!(watcher.status(second), Some(super::WatchStatus::Pending));
    let desired = watcher.shared.mailbox().desired.clone();
    let ack = owner.reconcile(&mut kernel, &desired, |_| false);
    super::publish_owner(&watcher.shared, &owner, ack, Vec::new());
    let batch = watcher.changes();
    assert_eq!(batch.armed.len(), 1);
    assert_eq!(batch.armed[0].watched, second);
    assert_eq!(batch.armed[0].generation, 2);
    assert_eq!(batch.armed[0].path, Path::new("/healthy"));
    assert!(watcher.follows(second));
    assert!(
        watcher.changes().armed.is_empty(),
        "the arm reload is consumed once"
    );
    watcher.forget(second);
    super::publish_owner(
        &watcher.shared,
        &owner,
        batch.armed,
        vec![Change {
            watched: second,
            what: What::Overflowed,
        }],
    );
    assert!(watcher.changes().armed.is_empty());
    assert!(
        watcher.changes().changes.is_empty(),
        "close rejects old events too"
    );
}

#[test]
fn async_classification_is_owner_work_and_excluded_targets_keep_fallback_status() {
    let watcher = stepped_watcher();
    let request = watcher.file(42, "/remote/document");
    let desired = watcher.shared.mailbox().desired.clone();
    let mut owner = super::WatchOwner::default();
    let mut kernel = Fake::default();
    let ack = owner.reconcile(&mut kernel, &desired, |path| {
        assert_eq!(path, Path::new("/remote/document"));
        true
    });
    assert_eq!(kernel.added, 0);
    super::publish_owner(&watcher.shared, &owner, ack, Vec::new());
    let batch = watcher.changes();
    assert_eq!(batch.armed[0].status, super::WatchStatus::Excluded);
    assert_eq!(watcher.status(request), Some(super::WatchStatus::Excluded));
    assert!(!watcher.follows(request));
}

#[test]
fn async_rearm_changes_keep_request_identity_and_update_cached_presence() {
    let watcher = stepped_watcher();
    let request = watcher.directory(7, "/home");
    let desired = watcher.shared.mailbox().desired.clone();
    let mut owner = super::WatchOwner::default();
    let mut kernel = Fake::with(&["/", "/home"], &[]);
    let ack = owner.reconcile(&mut kernel, &desired, |_| false);
    super::publish_owner(&watcher.shared, &owner, ack, Vec::new());
    watcher.changes();
    kernel.directories.remove(Path::new("/home"));
    let mut changes = Vec::new();
    owner.state.dispatch(
        &mut kernel,
        vec![raw(-1, ReadFlags::QUEUE_OVERFLOW, None)],
        &mut changes,
    );
    super::publish_owner(
        &watcher.shared,
        &owner,
        Vec::new(),
        owner.translate(bounded(changes)),
    );
    let batch = watcher.changes();
    assert!(
        batch.armed.is_empty(),
        "rearming is not another initial arm"
    );
    assert_eq!(
        batch.changes,
        vec![Change {
            watched: request,
            what: What::Overflowed
        }]
    );
    assert_eq!(
        watcher.status(request),
        Some(super::WatchStatus::Followed { present: false })
    );
}

#[test]
fn a_continuously_ready_reader_gets_exactly_one_fixed_buffer_per_dispatch() {
    let mut calls = 0;
    let batch = super::read_once(|buffer| {
        calls += 1;
        assert_eq!(buffer.len(), super::EVENT_BUFFER_BYTES);
        // This producer could fill every subsequent read too; the dispatcher
        // never asks for one. Each record is a complete nameless event.
        for header in buffer.as_chunks_mut::<16>().0 {
            header.fill(0);
            header[4..8].copy_from_slice(&ReadFlags::QUEUE_OVERFLOW.bits().to_ne_bytes());
        }
        Ok(buffer.len())
    })
    .unwrap();
    assert_eq!(calls, 1);
    assert_eq!(batch.len(), super::EVENT_BUFFER_BYTES / 16);
    let mut interruptions = 0;
    assert!(super::read_once(|_| {
        interruptions += 1;
        Err(Errno::INTR)
    })
    .unwrap()
    .is_empty());
    assert_eq!(interruptions, 1, "signals cannot extend a dispatch either");
}

#[test]
fn raw_fanout_is_coalesced_before_building_the_expanded_product() {
    let mut kernel = Fake::with(&["/", "/folder"], &[]);
    let mut state = State::default();
    let targets: Vec<_> = (0..32)
        .map(|_| state.add(&mut kernel, Path::new("/folder"), true).unwrap())
        .collect();
    let wd = kernel.wd("/folder");
    let mut out = Vec::new();
    state.dispatch(
        &mut kernel,
        (0..256)
            .map(|i| raw(wd, ReadFlags::CREATE, Some(&format!("entry-{i}"))))
            .collect(),
        &mut out,
    );
    assert_eq!(
        out.len(),
        targets.len(),
        "one refresh per target, without a temporary detailed product"
    );
    assert!(out.iter().all(|change| change.what == What::Overflowed));
    for target in targets {
        assert_eq!(
            out.iter().filter(|change| change.watched == target).count(),
            1
        );
    }
}

#[test]
fn a_rename_split_between_dispatches_keeps_refresh_custody_when_one_target_is_forgotten() {
    let mut kernel = Fake::with(&["/", "/folder"], &[]);
    let mut state = State::default();
    let left = state.add(&mut kernel, Path::new("/folder"), true).unwrap();
    let retained = state.add(&mut kernel, Path::new("/folder"), true).unwrap();
    let wd = kernel.wd("/folder");
    let mut out = Vec::new();
    state.dispatch(
        &mut kernel,
        vec![moved(wd, ReadFlags::MOVED_FROM, 19, "old")],
        &mut out,
    );
    state.held = bounded(out);
    state.forget(&mut kernel, left);
    let mut out = std::mem::take(&mut state.held);
    state.dispatch(
        &mut kernel,
        vec![moved(wd, ReadFlags::MOVED_TO, 19, "new")],
        &mut out,
    );
    assert_eq!(
        bounded(out),
        vec![Change {
            watched: retained,
            what: What::Overflowed
        }]
    );
    assert!(
        state.moving.is_none(),
        "no rename can outlive its captured owners"
    );
}

#[test]
fn an_atomic_save_split_between_dispatches_is_said_only_of_the_file_it_saved() {
    let mut kernel = Fake::with(
        &["/", "/film", "/film/one"],
        &["/film/film.list", "/film/copy.avi", "/film/one/take.png"],
    );
    let mut state = State::default();
    let mut follow = |path: &str, is_directory| {
        state
            .add(&mut kernel, Path::new(path), is_directory)
            .expect("followed")
    };
    let saved = follow("/film/film.list", false);
    let _beside = follow("/film/copy.avi", false);
    // Both are reached through the folder: one lies below it, and the other
    // waits for a folder of its own to be made in it.
    let _below = follow("/film/one/take.png", false);
    let _awaited = follow("/film/two/take.png", false);
    let folder = follow("/film", true);
    let wd = kernel.wd("/film");
    let partial = ".seeddesk-atomic.12.0.partial";

    let mut out = Vec::new();
    state.dispatch(
        &mut kernel,
        vec![moved(wd, ReadFlags::MOVED_FROM, 23, partial)],
        &mut out,
    );
    assert_eq!(
        out,
        vec![Change {
            watched: folder,
            what: What::Overflowed
        }],
        "the first half names none of the files"
    );

    let mut out = Vec::new();
    state.dispatch(
        &mut kernel,
        vec![moved(wd, ReadFlags::MOVED_TO, 23, "film.list")],
        &mut out,
    );
    assert_eq!(
        out,
        vec![
            Change {
                watched: saved,
                what: What::Modified
            },
            Change {
                watched: folder,
                what: What::Added(name("film.list"))
            },
        ]
    );
}

#[test]
fn the_first_half_of_a_split_rename_says_to_read_the_file_it_moved_again() {
    let mut kernel = Fake::with(&["/", "/film"], &["/film/film.list"]);
    let mut state = State::default();
    let mut follow = |path: &str| {
        state
            .add(&mut kernel, Path::new(path), false)
            .expect("followed")
    };
    let moved_away = follow("/film/film.list");
    let awaited = follow("/film/two/take.png");
    let wd = kernel.wd("/film");
    for (entry, concerned) in [("film.list", moved_away), ("two", awaited)] {
        let mut out = Vec::new();
        state.dispatch(
            &mut kernel,
            vec![moved(wd, ReadFlags::MOVED_FROM, 29, entry)],
            &mut out,
        );
        assert_eq!(
            out,
            vec![Change {
                watched: concerned,
                what: What::Overflowed
            }]
        );
    }
}

#[test]
fn a_file_beyond_parent_folders_is_followed_where_they_lead() {
    let mut kernel = Fake::with(
        &["/", "/films", "/films/one", "/shared"],
        &["/shared/take.mkv"],
    );
    let mut state = State::default();
    let take = state
        .add(
            &mut kernel,
            Path::new("/films/one/../../shared/take.mkv"),
            false,
        )
        .expect("follow it");
    assert!(state.present(take));
    let shared = kernel.wd("/shared");
    assert_eq!(
        state.role(take),
        Some((shared, Role::Holding(name("take.mkv"))))
    );
    assert_eq!(
        whats(&read(
            &mut state,
            &mut kernel,
            vec![
                moved(shared, ReadFlags::MOVED_FROM, 1, ".take.part"),
                moved(shared, ReadFlags::MOVED_TO, 1, "take.mkv"),
            ]
        )),
        [What::Modified]
    );
    // The folder the path comes through is one it needs.
    let one = kernel.wd("/films/one");
    kernel.directories.remove(Path::new("/films/one"));
    assert_eq!(
        whats(&read(
            &mut state,
            &mut kernel,
            vec![raw(one, ReadFlags::DELETE_SELF, None)]
        )),
        [What::Vanished]
    );
    let films = kernel.wd("/films");
    assert_eq!(
        state.role(take),
        Some((films, Role::Above(name("one")))),
        "nothing after a folder that is not there is there"
    );
    kernel.directories.insert("/films/one".into());
    assert_eq!(
        whats(&read(
            &mut state,
            &mut kernel,
            vec![raw(films, ReadFlags::CREATE, Some("one"))]
        )),
        [What::Appeared]
    );
    assert_eq!(
        state.role(take),
        Some((kernel.wd("/shared"), Role::Holding(name("take.mkv"))))
    );
}

#[test]
fn folders_around_a_parent_step_may_appear_later() {
    let mut kernel = Fake::with(&["/", "/films"], &["/films/music.mp3"]);
    let mut state = State::default();
    let take = state
        .add(
            &mut kernel,
            Path::new("/films/../shared/one/take.mkv"),
            false,
        )
        .expect("follow it");
    assert_eq!(
        state.role(take),
        Some((kernel.wd("/"), Role::Above(name("shared"))))
    );
    // Before the step: what it leads to is there, but not by this path.
    let music = state
        .add(
            &mut kernel,
            Path::new("/films/later/deeper/../../music.mp3"),
            false,
        )
        .expect("follow it");
    let folder = state
        .add(&mut kernel, Path::new("/films/later/.."), true)
        .expect("follow it");
    for watched in [music, folder] {
        assert!(!state.present(watched));
        assert_eq!(
            state.role(watched),
            Some((kernel.wd("/films"), Role::Above(name("later"))))
        );
    }

    for directory in ["/shared", "/shared/one"] {
        kernel.directories.insert(directory.into());
    }
    kernel.files.insert("/shared/one/take.mkv".into());
    let root = kernel.wd("/");
    assert_eq!(
        read(
            &mut state,
            &mut kernel,
            vec![raw(root, ReadFlags::CREATE, Some("shared"))]
        ),
        [Change {
            watched: take,
            what: What::Appeared
        }]
    );

    kernel.directories.insert("/films/later".into());
    let films = kernel.wd("/films");
    assert_eq!(
        read(
            &mut state,
            &mut kernel,
            vec![raw(films, ReadFlags::CREATE, Some("later"))]
        ),
        [Change {
            watched: folder,
            what: What::Appeared
        }]
    );
    let later = kernel.wd("/films/later");
    assert_eq!(
        state.role(music),
        Some((later, Role::Above(name("deeper")))),
        "one step further down"
    );
    kernel.directories.insert("/films/later/deeper".into());
    assert_eq!(
        read(
            &mut state,
            &mut kernel,
            vec![raw(later, ReadFlags::CREATE, Some("deeper"))]
        ),
        [Change {
            watched: music,
            what: What::Appeared
        }]
    );
    assert_eq!(
        state.role(music),
        Some((kernel.wd("/films"), Role::Holding(name("music.mp3"))))
    );
}

#[test]
fn a_parent_step_after_a_link_leads_above_what_the_link_names() {
    let mut kernel = Fake::with(
        &["/", "/films", "/storage", "/storage/one"],
        &["/storage/music.mp3"],
    );
    kernel
        .links
        .insert("/films/link".into(), "/storage/one".into());
    let mut state = State::default();
    let music = state
        .add(&mut kernel, Path::new("/films/link/../music.mp3"), false)
        .expect("follow it");
    assert!(state.present(music));
    assert_eq!(
        state.role(music),
        Some((kernel.wd("/storage"), Role::Holding(name("music.mp3"))))
    );
}

#[test]
fn a_parent_step_alone_leaves_no_path_unfollowed() {
    use super::left_unfollowed;
    let directory = crate::test_support::Directory::new("watch-parent-steps");
    directory.write("film/film.list", "");
    directory.write("shared/take.mkv", "");
    let at = fs::canonicalize(&directory.path).expect("its real path");
    for followed in [
        "film/../shared/take.mkv",
        "film/../shared/../film/./film.list",
        "film/../later/../shared/take.mkv",
    ] {
        assert!(!left_unfollowed(&at.join(followed)), "{followed}");
    }
    // Links stay unfollowed before and after the step, as they are without it.
    std::os::unix::fs::symlink(at.join("shared"), at.join("link")).expect("a link");
    for through in [
        "link/take.mkv",
        "link/../shared/take.mkv",
        "film/../link/take.mkv",
    ] {
        assert!(left_unfollowed(&at.join(through)), "{through}");
    }
    for session in [
        "/run/seeddesk-filesystems/fixture/file",
        "/home/../run/seeddesk-filesystems/fixture",
        "/run/seeddesk-filesystems/../../home",
        "/not-there/../run/seeddesk-filesystems/fixture",
        "../remote",
        "film/../remote",
    ] {
        assert!(left_unfollowed(Path::new(session)), "{session}");
    }
}
