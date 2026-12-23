use super::*;
use crate::files::{copy_detailed, copy_observed};

struct Scratch {
    path: PathBuf,
}

impl Scratch {
    fn new(name: &str) -> Self {
        Self {
            path: crate::test_scratch_directory("copy-stage", name),
        }
    }

    fn directory(&self, name: &str) -> PathBuf {
        let path = self.path.join(name);
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn file(&self, name: &str, bytes: &[u8], mode: u32) -> PathBuf {
        let path = self.path.join(name);
        seeddesk_atomic_file::write(&path, bytes).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        crate::remove_test_scratch(&self.path);
    }
}

fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path).unwrap().mode() & 0o7777
}

fn names(directory: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn partials(directory: &Path) -> Vec<String> {
    names(directory)
        .into_iter()
        .filter(|name| name.ends_with(PARTIAL_SUFFIX))
        .collect()
}

fn modified(path: &Path) -> (i64, i64) {
    let metadata = fs::symlink_metadata(path).unwrap();
    (metadata.mtime(), metadata.mtime_nsec())
}

fn set_modified(path: &Path, seconds: i64, nanoseconds: i64) {
    let times = rustix::fs::Timestamps {
        last_access: rustix::fs::Timespec {
            tv_sec: seconds,
            tv_nsec: 0,
        },
        last_modification: rustix::fs::Timespec {
            tv_sec: seconds,
            tv_nsec: nanoseconds,
        },
    };
    rustix::fs::utimensat(rustix::fs::CWD, path, &times, AtFlags::empty()).unwrap();
}

/// A folder holding an owner-only file, both with a modification time a
/// FAT drive could not hold.
fn dated_tree(scratch: &Scratch) -> PathBuf {
    let tree = scratch.directory("tree");
    let file = scratch.file("tree/notes", b"kept bytes", 0o600);
    fs::set_permissions(&tree, fs::Permissions::from_mode(0o700)).unwrap();
    set_modified(&file, 1_000_001, 500_000_000);
    set_modified(&tree, 1_000_003, 250_000_000);
    tree
}

fn device(path: &Path) -> u64 {
    fs::metadata(path).unwrap().dev()
}

#[test]
fn a_file_is_written_owner_only_under_a_hidden_name_and_published_when_complete() {
    let scratch = Scratch::new("hidden-name");
    let source = scratch.file("data", &vec![7; 5 * 1024 * 1024 / 2], 0o644);
    let into = scratch.directory("into");
    let mut seen = 0;
    let landed = copy_observed(&source, &into, &mut |amount| {
        if amount > 0 {
            seen += 1;
            assert_eq!(partials(&into), [".data.seeddesk-partial"]);
            assert_eq!(mode(&into.join(".data.seeddesk-partial")), 0o600);
            assert!(into.join("data").symlink_metadata().is_err());
        }
        true
    })
    .unwrap();
    assert!(seen > 0, "progress is told while it is hidden");
    assert_eq!(landed, into.join("data"));
    assert_eq!(names(&into), ["data"]);
    assert_eq!(fs::read(&landed).unwrap(), fs::read(&source).unwrap());
    assert_eq!(mode(&landed), 0o644);
}

#[test]
fn a_copy_keeps_its_sources_modification_times_and_modes_however_it_publishes() {
    let scratch = Scratch::new("kept-times");
    let tree = dated_tree(&scratch);
    for publish in [Publish::Rename, Publish::Link, Publish::InPlace] {
        let into = scratch.directory(&format!("{publish:?}"));
        let mut plans = CopyPlans::default();
        plans.learn(device(&into), publish);
        let finished = copy_detailed(&tree, &into, &mut |_| true, &mut plans).unwrap();
        assert!(finished.metadata_kept, "{publish:?}");
        let copied = finished.destination;
        assert_eq!(copied, into.join("tree"));
        assert_eq!(names(&copied), ["notes"], "{publish:?}");
        assert_eq!(fs::read(copied.join("notes")).unwrap(), b"kept bytes");
        assert_eq!(modified(&copied.join("notes")), (1_000_001, 500_000_000));
        assert_eq!(modified(&copied), (1_000_003, 250_000_000));
        assert_eq!(mode(&copied.join("notes")), 0o600);
        assert_eq!(mode(&copied), 0o700);
    }
}

#[test]
fn a_file_written_at_its_final_name_stays_owner_only_until_complete() {
    let scratch = Scratch::new("in-place");
    let source = scratch.file("data", &[1; 128 * 1024], 0o644);
    let into = scratch.directory("into");
    let mut plans = CopyPlans::default();
    plans.learn(device(&into), Publish::InPlace);
    let finished = copy_detailed(
        &source,
        &into,
        &mut |step| {
            if step.written() > 0 {
                assert_eq!(mode(&into.join("data")), 0o600);
                assert!(partials(&into).is_empty());
            }
            true
        },
        &mut plans,
    )
    .unwrap();
    assert_eq!(mode(&finished.destination), 0o644);

    // Stop removes the unfinished file from its final name too.
    let stopped = copy_detailed(&source, &into, &mut |step| step.written() == 0, &mut plans);
    assert!(stopped.unwrap_err().text.contains("Copy cancelled"));
    assert_eq!(names(&into), ["data"]);
}

#[test]
fn stop_removes_the_hidden_file_and_keeps_the_source() {
    let scratch = Scratch::new("stopped-file");
    let bytes = vec![37; 256 * 1024];
    let source = scratch.file("source", &bytes, 0o644);
    let into = scratch.directory("into");
    let mut transferred = 0;
    let error = copy_observed(&source, &into, &mut |amount| {
        transferred += amount;
        transferred < 64 * 1024
    })
    .unwrap_err();
    assert_eq!(error, "Copy cancelled.");
    assert!(names(&into).is_empty(), "nothing is left behind");
    assert_eq!(fs::read(&source).unwrap(), bytes);
    let later = copy_observed(&source, &into, &mut |_| true).unwrap();
    assert_eq!(later, into.join("source"));
    assert_eq!(fs::read(later).unwrap(), bytes);
}

#[test]
fn a_stopped_folder_copy_keeps_its_finished_files_owner_only_and_says_where() {
    let scratch = Scratch::new("stopped-folder");
    let tree = scratch.directory("tree");
    scratch.file("tree/a", &[1; 1024], 0o644);
    scratch.file("tree/b", &[2; 1024], 0o644);
    let into = scratch.directory("into");
    let mut files = 0;
    let error = copy_observed(&tree, &into, &mut |amount| {
        files += usize::from(amount > 0);
        files < 2
    })
    .unwrap_err();
    let copied = into.join("tree");
    assert!(error.contains("Copy incomplete"), "{error}");
    assert!(error.contains(&copied.display().to_string()), "{error}");
    assert_eq!(
        mode(&copied),
        0o700,
        "an unfinished folder stays owner-only"
    );
    assert_eq!(names(&copied).len(), 1, "the finished file only");
    assert!(partials(&copied).is_empty());
}

#[test]
fn a_hidden_name_left_by_a_crash_is_passed_over_and_left_alone() {
    let scratch = Scratch::new("left-partial");
    let source = scratch.file("data", b"mine", 0o644);
    let into = scratch.directory("into");
    let left = scratch.file("into/.data.seeddesk-partial", b"left", 0o600);
    let mut hidden = Vec::new();
    let landed = copy_observed(&source, &into, &mut |amount| {
        if amount > 0 {
            hidden = partials(&into);
        }
        true
    })
    .unwrap();
    assert_eq!(
        hidden,
        [".data.1.seeddesk-partial", ".data.seeddesk-partial"]
    );
    assert_eq!(fs::read(landed).unwrap(), b"mine");
    assert_eq!(fs::read(left).unwrap(), b"left");
}

#[test]
fn a_long_name_is_shortened_only_while_hidden() {
    let scratch = Scratch::new("long-name");
    // The hidden name has room for 237 bytes of it, which ends inside "ü".
    let name = format!("{}ü-tail.txt", "n".repeat(236));
    assert_eq!(name.len(), 247);
    let source = scratch.file(&name, b"long", 0o644);
    let into = scratch.directory("into");
    let mut hidden = Vec::new();
    let landed = copy_observed(&source, &into, &mut |amount| {
        if amount > 0 {
            hidden = partials(&into);
        }
        true
    })
    .unwrap();
    let [partial] = hidden.as_slice() else {
        panic!("one hidden file: {hidden:?}");
    };
    assert_eq!(
        partial.as_str(),
        format!(".{}.seeddesk-partial", "n".repeat(236)),
        "never half a character"
    );
    assert_eq!(landed, into.join(&name));
    assert_eq!(fs::read(landed).unwrap(), b"long");
}

#[test]
fn a_folder_its_owner_cannot_write_is_filled_before_it_takes_its_mode() {
    let scratch = Scratch::new("read-only-folder");
    let tree = scratch.directory("tree");
    scratch.file("tree/a", b"one", 0o444);
    fs::set_permissions(&tree, fs::Permissions::from_mode(0o555)).unwrap();
    let into = scratch.directory("into");
    let landed = copy_observed(&tree, &into, &mut |_| true).unwrap();
    assert_eq!(mode(&landed), 0o555);
    assert_eq!(mode(&landed.join("a")), 0o444);
    assert_eq!(fs::read(landed.join("a")).unwrap(), b"one");
    for folder in [&tree, &landed] {
        fs::set_permissions(folder, fs::Permissions::from_mode(0o755)).unwrap();
    }
}
