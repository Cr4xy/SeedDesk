use super::*;
use crate::test_support::{isolated_test, isolated_test_on_a_volume};
use std::ffi::OsString;
use std::fs;
use std::io::{Seek, SeekFrom, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};

fn put(p: impl AsRef<Path>, b: impl AsRef<[u8]>) {
    seeddesk_atomic_file::write(p.as_ref(), b.as_ref()).unwrap();
}
fn mv(s: &Path, d: &Path) -> Result<Moved, Presented> {
    move_observed(s, d, None, &mut |_| true)
}
fn os(b: &[u8]) -> OsString {
    OsString::from_vec(b.to_vec())
}
fn stages(folder: &Path) -> Vec<PathBuf> {
    fs::read_dir(folder)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            p.file_name()
                .unwrap()
                .as_bytes()
                .starts_with(b".seeddesk-transfer-")
        })
        .collect()
}

fn with_fixture_mount(point: &Path, kind: &str, source: &str) -> MountTable {
    let mut bytes = fs::read("/proc/self/mountinfo").unwrap();
    let table = MountTable::from_bytes(&bytes).unwrap();
    let parent = table.mount_for(point).unwrap().id;
    let id = table.mounts().iter().map(|m| m.id).max().unwrap() + 1;
    bytes.extend_from_slice(
        format!(
            "{id} {parent} 0:999 / {} rw - {kind} {source} rw\n",
            point.display()
        )
        .as_bytes(),
    );
    MountTable::from_bytes(&bytes).unwrap()
}

fn private_tree(at: &Path) {
    fs::create_dir(at).unwrap();
    put(at.join("notes"), b"kept bytes");
    let odd = rustix::fs::Timestamps {
        last_access: rustix::fs::Timespec {
            tv_sec: 1_000_001,
            tv_nsec: 0,
        },
        last_modification: rustix::fs::Timespec {
            tv_sec: 1_000_001,
            tv_nsec: 500_000_000,
        },
    };
    for (p, mode) in [(at.join("notes"), 0o600), (at.to_owned(), 0o700)] {
        fs::set_permissions(&p, fs::Permissions::from_mode(mode)).unwrap();
        rustix::fs::utimensat(rustix::fs::CWD, &p, &odd, rustix::fs::AtFlags::empty()).unwrap();
    }
}

fn pair(home: &Path, volume: &Path, name: &str) -> (PathBuf, PathBuf) {
    let (h, v) = (home.join(name), volume.join(name));
    fs::create_dir_all(&h).unwrap();
    fs::create_dir_all(&v).unwrap();
    (h, v)
}

#[test]
fn preflight_and_mount_identity_admission() {
    const DIFF_FS: &str = "These locations are on different filesystems. Copy the item first, then decide separately how to remove the original.";
    for kind in ["nfs", "fuse.sshfs"] {
        let raw = format!(
            "1 0 8:1 / / rw - ext4 /dev/root rw\n2 1 0:2 / /remote rw - {kind} server:/a rw\n"
        );
        let table = MountTable::from_bytes(raw.as_bytes()).unwrap();
        let src = table.mount_for(Path::new("/remote/one")).unwrap();
        let into = table.mount_for(Path::new("/remote/into")).unwrap();
        assert!(src.id == into.id && !src.local_files());
        assert!(!preflight(
            &[PathBuf::from("/remote/one")],
            Path::new("/remote/into"),
            &table
        )
        .unwrap());
        assert_eq!(
            preflight(
                &[PathBuf::from("/remote/one")],
                Path::new("/local-destination-does-not-exist"),
                &table
            )
            .unwrap_err()
            .text,
            DIFF_FS
        );
        assert_eq!(
            preflight(
                &[PathBuf::from("/local-source-does-not-exist")],
                Path::new("/remote/into"),
                &table
            )
            .unwrap_err()
            .text,
            DIFF_FS
        );
    }

    let table = MountTable::from_bytes(
        b"1 0 8:1 / / rw - ext4 fixture rw\n2 1 0:2 / /remote rw - autofs fixture rw\n",
    )
    .unwrap();
    assert_eq!(
        tree::admit_mount(&table, Path::new("/local"), Some(1), None).unwrap(),
        1
    );
    for obs in [None, Some(2), Some(999)] {
        assert!(tree::admit_mount(&table, Path::new("/local"), obs, None).is_err());
    }
    assert!(tree::admit_mount(&table, Path::new("/remote/child"), Some(2), None).is_err());
    assert!(tree::admit_mount(&table, Path::new("/local"), Some(1), Some(3)).is_err());
}

#[test]
fn same_filesystem_rename_alias_and_nested_mount_guards() {
    let Some(e) = isolated_test("transfer-local") else {
        return;
    };

    // Same-filesystem move uses rename and preserves inode, mode, and mtime.
    let rename_dir = e.home.join("rename");
    let into = rename_dir.join("into");
    fs::create_dir_all(&into).unwrap();
    let src = rename_dir.join("raw");
    put(&src, b"kept");
    fs::set_permissions(&src, fs::Permissions::from_mode(0o640)).unwrap();
    let stat = |p: &Path| {
        let m = fs::metadata(p).unwrap();
        (m.dev(), m.ino(), m.mode(), m.mtime(), m.mtime_nsec())
    };
    let before = stat(&src);
    assert!(!needs_copy(std::slice::from_ref(&src), &into).unwrap());
    let res = mv(&src, &into).unwrap();
    assert_eq!(before, stat(&res.destination));
    assert!(!src.exists() && res.original_in_trash.is_none() && res.warning.is_none());

    // Identity alias check catches a destination with a different drawn path.
    let alias_src = e.home.join("alias/source");
    fs::create_dir_all(alias_src.join("child")).unwrap();
    let real = MountTable::read().unwrap();
    let opened = tree::Source::open(&alias_src, &real).unwrap();
    let mut dst = tree::Directory::open(&opened.logical.join("child"), &real).unwrap();
    dst.logical = PathBuf::from("/another-mounted-alias");
    assert!(tree::check_alias(&opened, &dst)
        .unwrap_err()
        .text
        .contains("alias"));

    // Nested remote and bind mounts stop before reading; remote Trash is refused before creation.
    let nested_root = e.home.join("nested");
    let src = nested_root.join("source");
    let nested = src.join("mounted");
    fs::create_dir_all(&nested).unwrap();
    let _perms = crate::test_support::Permissions::set(&nested, 0o000);
    let obs = tree::Source::open(&src, &real).unwrap();
    let into = tree::Directory::open(&nested_root, &real).unwrap();
    for kind in ["nfs", "ext4"] {
        let table = with_fixture_mount(&nested, kind, "fixture");
        let payload = into.path().join(format!("copy-{kind}"));
        let err = tree::copy(&obs, &payload, &table, &mut |_| true)
            .err()
            .expect("nested stops")
            .text;
        assert!(
            err.contains("not supported local storage")
                || err.contains("Another mounted filesystem"),
            "{err}"
        );
        assert!(src.exists() && !payload.join("mounted").exists());
    }
    let trash = crate::homes::Home::Data.of_session().unwrap().join("Trash");
    let remote = with_fixture_mount(&trash, "nfs", "fixture");
    assert!(tree::check_trash_storage(&obs, &remote)
        .unwrap_err()
        .text
        .contains("not supported local storage"));
    assert!(!trash.exists());
}

#[test]
fn cross_volume_exdev_metadata_sparse_undo_and_large_tree() {
    let Some(e) = isolated_test_on_a_volume("transfer-volume-core") else {
        return;
    };
    let vol = e.volume.unwrap();

    // Real EXDEV copy trashes original and preserves raw names, xattrs, empty dirs, and symlinks.
    let (h, v) = pair(&e.home, &vol, "exdev");
    let src = h.join(os(b"tree\xff\n%"));
    fs::create_dir_all(src.join("empty")).unwrap();
    let raw = os(b"file\xfe");
    put(src.join(&raw), b"content");
    fs::set_permissions(src.join(&raw), fs::Permissions::from_mode(0o640)).unwrap();
    symlink(os(b"missing\xff"), src.join("dangling")).unwrap();
    rustix::fs::setxattr(
        src.join(&raw),
        "user.transfer-test",
        b"retained",
        rustix::fs::XattrFlags::empty(),
    )
    .unwrap();
    assert!(needs_copy(std::slice::from_ref(&src), &v).unwrap());
    assert_eq!(
        crate::recovery::rename_exclusive(&src, &v.join("nope")).unwrap_err(),
        rustix::io::Errno::XDEV
    );
    let res = mv(&src, &v).unwrap();
    assert!(res.warning.is_none(), "{:?}", res.warning);
    let item = res.original_in_trash.unwrap();
    assert_eq!(
        fs::metadata(&item.entry.path).unwrap().dev(),
        fs::metadata(&e.home).unwrap().dev()
    );
    assert_eq!(
        res.destination.file_name().unwrap().as_bytes(),
        src.file_name().unwrap().as_bytes()
    );
    assert_eq!(fs::read(res.destination.join(&raw)).unwrap(), b"content");
    assert_eq!(
        fs::read_link(res.destination.join("dangling"))
            .unwrap()
            .as_os_str()
            .as_bytes(),
        b"missing\xff"
    );
    assert!(res.destination.join("empty").is_dir() && !src.exists() && stages(&v).is_empty());
    crate::trash::restore(&item, None).unwrap();
    assert_eq!(fs::read(src.join(raw)).unwrap(), b"content");

    let (link, target) = (h.join(os(b"root-link\xff")), os(b"missing-root\xfe"));
    symlink(&target, &link).unwrap();
    let moved = mv(&link, &v).unwrap();
    assert!(moved.warning.is_none(), "{:?}", moved.warning);
    assert_eq!(
        fs::read_link(&moved.destination).unwrap().as_os_str(),
        target
    );
    assert!(fs::symlink_metadata(&link).is_err());
    let orig = moved.original_in_trash.unwrap();
    assert_eq!(fs::read_link(&orig.entry.path).unwrap().as_os_str(), target);
    crate::trash::restore(&orig, None).unwrap();
    assert_eq!(fs::read_link(&link).unwrap().as_os_str(), target);

    // Large tree (>4096 entries) still retains undo.
    let (h, v) = pair(&e.home, &vol, "stream-tree");
    let src = h.join("many");
    fs::create_dir(&src).unwrap();
    for n in 0..4100 {
        symlink("absent", src.join(format!("link-{n}"))).unwrap();
    }
    let res = mv(&src, &v).unwrap();
    assert!(res.warning.is_none() && res.undo.is_some() && res.original_in_trash.is_some());
    assert_eq!(fs::read_dir(&res.destination).unwrap().count(), 4100);
    res.undo.unwrap().undo().unwrap();
    assert_eq!(
        (
            fs::read_dir(&src).unwrap().count(),
            fs::read_dir(&res.destination).unwrap().count()
        ),
        (4100, 4100)
    );

    // Verified transfer undo restores original and explicitly keeps the published copy.
    let (h, v) = pair(&e.home, &vol, "safe-undo");
    let src = h.join("source");
    fs::create_dir(&src).unwrap();
    put(src.join("child"), b"kept");
    let res = mv(&src, &v).unwrap();
    assert!(res.warning.is_none(), "{:?}", res.warning);
    let words = res
        .undo
        .expect("safe history")
        .undo()
        .unwrap()
        .unwrap()
        .text;
    assert!(
        words.contains("original was restored")
            && words.contains(&res.destination.display().to_string())
    );
    assert_eq!(
        (
            fs::read(src.join("child")).unwrap(),
            fs::read(res.destination.join("child")).unwrap()
        ),
        (b"kept".to_vec(), b"kept".to_vec())
    );

    // Destination preserves permissions and sub-second mtimes.
    let (h, v) = pair(&e.home, &vol, "kept-metadata");
    let src = h.join("tree");
    private_tree(&src);
    let res = mv(&src, &v).unwrap();
    assert!(res.warning.is_none() && res.metadata_kept);
    for (p, mode) in [
        (res.destination.join("notes"), 0o600),
        (res.destination.clone(), 0o700),
    ] {
        let m = fs::metadata(&p).unwrap();
        assert_eq!(
            (m.mode() & 0o777, m.mtime(), m.mtime_nsec()),
            (mode, 1_000_001, 500_000_000),
            "{}",
            p.display()
        );
    }

    // Sparse files verify logical bytes and Trash recovery.
    let (h, v) = pair(&e.home, &vol, "sparse");
    let src = v.join("sparse");
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&src)
        .unwrap();
    file.set_len(1024 * 1024).unwrap();
    file.seek(SeekFrom::Start(8192)).unwrap();
    file.write_all(b"island").unwrap();
    file.sync_all().unwrap();
    assert!(file.metadata().unwrap().blocks() * 512 < 1024 * 1024);
    let res = mv(&src, &h).unwrap();
    assert!(res.warning.is_none() && res.undo.is_some() && !src.exists());
    let rec = res.original_in_trash.unwrap();
    let bytes = fs::read(&res.destination).unwrap();
    assert_eq!(
        (
            fs::read(&rec.entry.path).unwrap(),
            bytes.len(),
            &bytes[8192..8198]
        ),
        (bytes.clone(), 1024 * 1024, b"island".as_slice())
    );
    assert!(bytes[..8192].iter().all(|b| *b == 0));
    crate::trash::restore(&rec, None).unwrap();
    assert_eq!(fs::read(&src).unwrap(), bytes);

    // Hard links keep original and warn copy-only.
    let (h, v) = pair(&e.home, &vol, "hardlinks");
    let src = h.join("source");
    put(&src, b"original");
    fs::hard_link(&src, h.join("also")).unwrap();
    let res = mv(&src, &v).unwrap();
    assert!(res.original_in_trash.is_none() && res.warning.unwrap().text.contains("hard links"));
    assert!(src.exists() && fs::read(res.destination).unwrap() == b"original");
}

#[test]
fn cross_volume_races_cancellation_and_crash_stage_cleanup() {
    let Some(e) = isolated_test_on_a_volume("transfer-volume-races") else {
        return;
    };
    let vol = e.volume.unwrap();

    // Source edited mid-stream is kept and not published.
    let (h, v) = pair(&e.home, &vol, "live-change");
    let src = h.join("source");
    put(&src, vec![1; 128 * 1024]);
    let mut changed = false;
    let err = move_observed(&src, &v, None, &mut |step| {
        let n = step.written();
        if n > 0 && !changed {
            changed = true;
            #[allow(clippy::disallowed_methods)]
            fs::write(&src, b"edited during copy").unwrap();
        }
        true
    })
    .unwrap_err()
    .text;
    assert!(
        err.contains("changed")
            && fs::read(&src).unwrap() == b"edited during copy"
            && !v.join("source").exists()
    );

    // Stop while copying removes staging directory and keeps original.
    let (h, v) = pair(&e.home, &vol, "cancel");
    let src = h.join("large");
    put(&src, vec![7; 256 * 1024]);
    let mut staged = Vec::new();
    let err = move_observed(&src, &v, None, &mut |step| {
        let n = step.written();
        if n > 0 {
            staged = stages(&v);
        }
        n == 0
    })
    .unwrap_err()
    .text;
    assert!(err.contains("Cancelled") && staged.len() == 1, "{err}");
    assert!(
        stages(&v).is_empty()
            && fs::read(&src).unwrap().len() == 256 * 1024
            && !v.join("large").exists()
    );

    // Destination name raced during copy is never overwritten.
    let (h, v) = pair(&e.home, &vol, "collision");
    let src = h.join("one");
    put(&src, b"original");
    let mut raced = false;
    let res = move_observed(&src, &v, None, &mut |step| {
        let n = step.written();
        if n > 0 && !raced {
            raced = true;
            put(v.join("one"), b"racer");
        }
        true
    })
    .unwrap();
    assert!(
        res.warning.is_none()
            && res.destination != v.join("one")
            && res.original_in_trash.is_some()
    );
    assert_eq!(
        (
            fs::read(v.join("one")).unwrap(),
            fs::read(&res.destination).unwrap()
        ),
        (b"racer".to_vec(), b"original".to_vec())
    );

    // Destination folder replaced mid-copy keeps original and leaves no stage.
    let (h, v) = pair(&e.home, &vol, "parent-race");
    let (src, into, held) = (h.join("source"), v.join("into"), v.join("renamed-into"));
    put(&src, b"original");
    fs::create_dir(&into).unwrap();
    let mut replaced = false;
    let err = move_observed(&src, &into, None, &mut |step| {
        let n = step.written();
        if n > 0 && !replaced {
            replaced = true;
            fs::rename(&into, &held).unwrap();
            fs::create_dir(&into).unwrap();
        }
        true
    })
    .unwrap_err()
    .text;
    assert!(err.contains("destination folder changed"), "{err}");
    assert_eq!(fs::read(&src).unwrap(), b"original");
    assert!(
        fs::read_dir(&into).unwrap().next().is_none()
            && fs::read_dir(&held).unwrap().next().is_none()
    );

    // Original changed after copy publication is kept beside copy with warning.
    let (h, v) = pair(&e.home, &vol, "changed-before-trash");
    let src = h.join("source");
    put(&src, b"original");
    let mut changed = false;
    let res = move_observed(&src, &v, None, &mut |_| {
        if v.join("source").exists() && !changed {
            changed = true;
            fs::set_permissions(&src, fs::Permissions::from_mode(0o600)).unwrap();
        }
        true
    })
    .unwrap();
    assert!(
        changed
            && res.original_in_trash.is_none()
            && res.warning.unwrap().text.contains("changed")
            && stages(&v).is_empty()
    );
    assert_eq!(
        (fs::read(&src).unwrap(), fs::read(&res.destination).unwrap()),
        (b"original".to_vec(), b"original".to_vec())
    );

    // Stop after copy publication keeps both.
    let (h, v) = pair(&e.home, &vol, "late-cancel");
    let src = h.join("source");
    put(&src, b"original");
    let res = move_observed(&src, &v, None, &mut |_| !v.join("source").exists()).unwrap();
    assert!(res.original_in_trash.is_none() && res.warning.unwrap().text.contains("stopped"));
    assert_eq!(
        (fs::read(&src).unwrap(), fs::read(&res.destination).unwrap()),
        (b"original".to_vec(), b"original".to_vec())
    );

    // Crash-left transfer stage is recorded under the destination's logical path,
    // survives while live, and is removed once abandoned.
    let (_, v) = pair(&e.home, &vol, "crash-stage");
    let into = tree::Directory::open(&v, &MountTable::read().unwrap()).unwrap();
    let mut stage = Stage::beside(&into.file, &into.logical).unwrap();
    assert_eq!(
        stage.claim.as_ref().unwrap().workspace().parent(),
        Some(v.as_path())
    );
    let payload = tree::anchor(&stage.file).join("payload");
    put(&payload, b"half a copy");
    crate::archive::remove_leftover_workspaces();
    assert!(payload.exists());
    stage.claim.take().unwrap().keep();
    drop(stage);
    crate::archive::remove_leftover_workspaces();
    assert!(stages(&v).is_empty());

    // A stage swapped for another folder after a crash is left alone.
    let mut swapped = Stage::beside(&into.file, &into.logical).unwrap();
    let swapped_path = swapped.claim.as_ref().unwrap().workspace().to_owned();
    swapped.claim.take().unwrap().keep();
    drop(swapped);
    let aside = v.join("aside");
    fs::rename(&swapped_path, &aside).unwrap();
    fs::create_dir(&swapped_path).unwrap();
    put(swapped_path.join("letter.txt"), b"keep");
    crate::archive::remove_leftover_workspaces();
    assert_eq!(fs::read(swapped_path.join("letter.txt")).unwrap(), b"keep");
    assert!(aside.is_dir());
}

#[test]
fn a_move_reports_the_bytes_it_copies_and_again_the_bytes_it_compares() {
    let Some(e) = isolated_test_on_a_volume("transfer-volume-steps") else {
        return;
    };
    let vol = e.volume.unwrap();
    let (h, v) = pair(&e.home, &vol, "steps");
    let src = h.join("tree");
    fs::create_dir(&src).unwrap();
    put(src.join("big"), vec![3; 200 * 1024]);
    put(src.join("small"), b"abc");
    let bytes = 200 * 1024 + 3;
    let measured = measure(&src, &v, &mut |_| true);
    assert_eq!(measured, Some(bytes));
    assert_eq!(measure(&src, &h, &mut |_| true), Some(0), "a rename");
    assert_eq!(measure(&h.join("gone"), &v, &mut |_| true), None);
    assert_eq!(measure(&src, &v, &mut |_| false), None, "stopped");

    let (mut written, mut compared) = (0, 0);
    let (mut copying, mut verifying) = (Vec::new(), Vec::new());
    let moved = move_observed(&src, &v, measured, &mut |step| {
        match step {
            Step::Wrote(bytes) => {
                assert!(verifying.is_empty());
                written += bytes;
            }
            Step::Compared(bytes) => compared += bytes,
            Step::Copying(name) => copying.push(name.to_owned()),
            Step::Verifying(name) => verifying.push(name.to_owned()),
            Step::Check | Step::Discarded(_) | Step::Skipped(_) => {}
        }
        true
    })
    .unwrap();
    assert!(moved.original_in_trash.is_some(), "{:?}", moved.warning);
    assert_eq!((written, compared), (bytes, bytes));
    copying.sort();
    verifying.sort();
    assert_eq!(copying, ["big", "small"]);
    assert_eq!(verifying, ["big", "small"]);
}

#[test]
fn a_taken_name_on_another_drive_is_asked_about_and_undo_restores_both_sides() {
    use crate::conflict::{Answer, Conflict};
    let Some(e) = isolated_test_on_a_volume("transfer-volume-conflict") else {
        return;
    };
    let vol = e.volume.unwrap();
    let (h, v) = pair(&e.home, &vol, "conflict");
    let mut history = History::default();
    let run = |history: &mut History, source: &Path, answers: &[Choice]| {
        let mut answers = answers.iter();
        let mut asked: Vec<Conflict> = Vec::new();
        let mut ask = |conflict: &Conflict| {
            asked.push(conflict.clone());
            answers.next().map(|choice| Answer {
                choice: *choice,
                all: false,
            })
        };
        let mut resolver = Resolver::new(Operation::Move, &mut ask);
        let mut journal = Journal::new(history);
        let moved = move_resolved(source, &v, None, &mut |_| true, &mut resolver, &mut journal)
            .map(|moved| {
                moved.map(|mut moved| {
                    if let Some(record) = moved.undo.take() {
                        journal.push(record);
                    }
                    moved
                })
            });
        journal.finish();
        (moved, asked)
    };
    let text = |path: &Path| fs::read_to_string(path).unwrap();
    let (src, there) = (h.join("a.txt"), v.join("a.txt"));
    put(&src, "new");
    put(&there, "old");

    let (skipped, asked) = run(&mut history, &src, &[Choice::Skip]);
    assert!(skipped.unwrap().is_none() && src.exists() && asked.len() == 1);
    assert_eq!(
        (&asked[0].source.path, &asked[0].existing.path),
        (&src, &there)
    );
    let (stopped_here, _) = run(&mut history, &src, &[]);
    assert!(stopped_here.unwrap_err().text.contains("Cancelled"));
    assert_eq!((text(&src), text(&there)), ("new".into(), "old".into()));

    let (both, _) = run(&mut history, &src, &[Choice::KeepBoth]);
    let both = both.unwrap().unwrap();
    assert_eq!(both.destination, v.join("a (2).txt"));
    assert_eq!(history.undo(|_, _| ()).unwrap(), 1);
    assert!(src.exists() && both.destination.exists());

    let (replaced, asked) = run(&mut history, &src, &[Choice::Replace]);
    let replaced = replaced.unwrap().unwrap();
    assert!(asked[0].trash_available_for_replace());
    assert_eq!(
        (replaced.destination.clone(), text(&there)),
        (there.clone(), "new".into())
    );
    assert!(!src.exists() && stages(&v).is_empty());
    assert_eq!(history.undo(|_, _| ()).unwrap(), 1);
    assert_eq!((text(&src), text(&there)), ("new".into(), "old".into()));

    for (path, words) in [
        (h.join("album/one"), "new one"),
        (h.join("album/deep/two"), "new two"),
        (v.join("album/one"), "old one"),
        (v.join("album/deep/kept"), "kept"),
    ] {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        put(path, words);
    }
    let (merged, asked) = run(
        &mut history,
        &h.join("album"),
        &[Choice::Merge, Choice::Merge, Choice::Replace],
    );
    let merged = merged.unwrap().unwrap();
    assert!(merged.recorded && !merged.left && merged.warning.is_none());
    assert_eq!(asked.len(), 3);
    assert!(!h.join("album").exists());
    assert_eq!(text(&v.join("album/one")), "new one");
    assert_eq!(text(&v.join("album/deep/two")), "new two");
    assert_eq!(history.undo(|_, _| ()).unwrap(), 2);
    assert_eq!(text(&h.join("album/one")), "new one");
    assert_eq!(text(&h.join("album/deep/two")), "new two");
    assert_eq!(text(&v.join("album/one")), "old one");
    assert_eq!(text(&v.join("album/deep/kept")), "kept");
}

#[test]
fn cross_volume_refusals_follow_the_language() {
    let german = crate::regional::Preferences {
        language: crate::regional::Language::German,
        ..crate::regional::Preferences::default()
    };
    let refused = needs_copy(&[PathBuf::from("/a/../b")], Path::new("/")).unwrap_err();
    assert!(refused.text.contains("ordinary full path"));
    crate::regional::with_preferences(&german, || {
        assert!(ui::render(refused.message.as_ref().unwrap()).contains("vollständigen Pfad"));
    });
}
