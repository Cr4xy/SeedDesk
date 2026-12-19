use super::*;
use crate::files::PreviewRevision;
use crate::{files, localtime::unix_seconds};
use std::{
    cell::Cell,
    ffi::OsString,
    fs,
    os::unix::ffi::OsStringExt,
    os::unix::fs::{symlink, MetadataExt, PermissionsExt},
    path::PathBuf,
    rc::Rc,
};

struct Fixture(PathBuf);

impl Fixture {
    fn new(name: &str) -> Self {
        Self(crate::test_scratch_directory("listing-entry", name))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        crate::remove_test_scratch(&self.0);
    }
}

fn entry() -> Entry {
    Entry {
        path: OsString::from_vec(b"/raw/\xff\0".to_vec()).into(),
        name: "raw_\u{fffd}".into(),
        kind: Kind::File,
        link: true,
        size: u64::MAX,
        total: Some(0),
        modified: Some(i64::MIN),
        preview_revision: Some(PreviewRevision {
            seconds: -1,
            nanoseconds: 987_654_321,
            device: u64::MAX,
            inode: 42,
        }),
        executable: true,
        facts: Facts::Known,
    }
}

#[test]
fn heap_accounting_counts_reserved_capacity_without_inline_storage() {
    let mut value = entry();
    value.path.reserve(1000);
    value.name.reserve(2000);
    let mut reason = String::from("details unavailable");
    reason.reserve(3000);
    let reason_capacity = reason.capacity();
    assert!(value.path.capacity() > value.path.as_os_str().len());
    assert!(value.name.capacity() > value.name.len());
    assert!(reason_capacity > reason.len());
    for (facts, extra) in [
        (Facts::Known, 0),
        (Facts::Pending, 0),
        (Facts::Unreadable(reason), reason_capacity),
    ] {
        value.facts = facts;
        assert_eq!(
            value.heap_bytes(),
            value.path.capacity() + value.name.capacity() + extra
        );
    }
}

fn sorted(mut rows: Vec<Entry>) -> Vec<Entry> {
    rows.sort_by(|left, right| left.path.cmp(&right.path));
    rows
}

#[test]
fn scanner_keeps_raw_names_followed_links_executables_and_nonregular_rows() {
    let fixture = Fixture::new("metadata");
    let root = &fixture.0;
    fs::create_dir(root.join("folder")).unwrap();
    seeddesk_atomic_file::write(root.join("run"), b"program").unwrap();
    fs::set_permissions(root.join("run"), fs::Permissions::from_mode(0o751)).unwrap();
    seeddesk_atomic_file::write(root.join(".hidden"), b"").unwrap();
    let raw = root.join(OsString::from_vec(b"raw-\xff".to_vec()));
    seeddesk_atomic_file::write(&raw, b"raw").unwrap();
    symlink("run", root.join("file-link")).unwrap();
    symlink("folder", root.join("directory-link")).unwrap();
    symlink("absent", root.join("broken")).unwrap();
    rustix::fs::mkfifoat(rustix::fs::CWD, root.join("pipe"), rustix::fs::Mode::RUSR).unwrap();

    let mut rows = Vec::new();
    assert_eq!(
        scan_observed(root, &mut || false, &mut |row| {
            rows.push(row);
            Ok(())
        })
        .unwrap(),
        ScanOutcome::Complete
    );
    assert_eq!(rows.len(), 8);
    let find = |path: &Path| rows.iter().find(|row| row.path == path).unwrap();
    assert_eq!(find(&raw).name, "raw-\u{fffd}");
    assert!(find(&root.join(".hidden")).hidden());
    let run = find(&root.join("run"));
    let link = find(&root.join("file-link"));
    assert_eq!(
        (run.kind, run.link, run.size, run.executable),
        (Kind::File, false, 7, true)
    );
    assert_eq!(
        (link.kind, link.link, link.size, link.executable),
        (Kind::File, true, 7, true)
    );
    assert_eq!(run.preview_revision, link.preview_revision);
    let data = fs::metadata(root.join("run")).unwrap();
    let revision = run.preview_revision.unwrap();
    assert_eq!(
        (
            revision.seconds,
            revision.nanoseconds,
            revision.device,
            revision.inode
        ),
        (data.mtime(), data.mtime_nsec(), data.dev(), data.ino())
    );
    assert_eq!(run.modified, Some(unix_seconds(data.modified().unwrap())));
    assert!(rows.iter().all(Entry::facts_known));
    let folder = find(&root.join("directory-link"));
    assert_eq!(
        (folder.kind, folder.link, folder.executable, folder.total),
        (Kind::Directory, true, false, None)
    );
    let broken = find(&root.join("broken"));
    assert_eq!(
        (
            broken.kind,
            broken.link,
            broken.size,
            broken.modified,
            broken.preview_revision,
            broken.executable
        ),
        (Kind::Other, true, 0, None, None, false)
    );
    let pipe = find(&root.join("pipe"));
    assert_eq!(
        (pipe.kind, pipe.link, pipe.executable),
        (Kind::Other, false, false)
    );
    assert_eq!(
        sorted(rows),
        sorted(
            files::list_detailed(root, LinkPolicy::Follow)
                .unwrap()
                .entries
        )
    );
}

// This reader controls names and metadata independently, including cancellation
// during a single filesystem question, without relying on host permissions.
type ObserveFn<'a> = Box<dyn FnMut(&Path) -> io::Result<Observed> + 'a>;

struct Scripted<'a> {
    names: Option<Box<dyn Iterator<Item = io::Result<OsString>>>>,
    own: ObserveFn<'a>,
    target: ObserveFn<'a>,
}

impl<'a> Scripted<'a> {
    fn new(
        names: impl Iterator<Item = io::Result<OsString>> + 'static,
        own: impl FnMut(&Path) -> io::Result<Observed> + 'a,
        target: impl FnMut(&Path) -> io::Result<Observed> + 'a,
    ) -> Self {
        Self {
            names: Some(Box::new(names)),
            own: Box::new(own),
            target: Box::new(target),
        }
    }
}

impl DirectoryReader for Scripted<'_> {
    fn names(&mut self, _: &Path) -> io::Result<Box<dyn Iterator<Item = io::Result<OsString>>>> {
        Ok(self.names.take().expect("one enumeration"))
    }
    fn lstat(&mut self, path: &Path) -> io::Result<Observed> {
        (self.own)(path)
    }
    fn stat(&mut self, path: &Path) -> io::Result<Observed> {
        (self.target)(path)
    }
}

fn observed(kind: Kind, link: bool) -> Observed {
    Observed {
        kind,
        link,
        size: 27,
        modified: Some(-7),
        revision: None,
        mode: 0o751,
    }
}

fn names() -> impl Iterator<Item = io::Result<OsString>> {
    ["first", "second"].into_iter().map(|name| Ok(name.into()))
}

#[test]
fn unreadable_individual_metadata_keeps_reason_and_never_follows() {
    let reads = Cell::new(0);
    let mut reader = Scripted::new(
        names(),
        |_| {
            reads.set(reads.get() + 1);
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "fixture metadata denied",
            ))
        },
        |_| panic!("lstat failure must not follow"),
    );
    let mut rows = Vec::new();
    assert_eq!(
        scan_with_reader(
            &mut reader,
            Path::new("/input"),
            LinkPolicy::Follow,
            &mut || false,
            &mut |row| {
                rows.push(row);
                Ok(())
            }
        )
        .unwrap(),
        ScanOutcome::Complete
    );
    assert_eq!(reads.get(), 2);
    for (row, name) in rows.iter().zip(["first", "second"]) {
        assert_eq!(
            *row,
            unread(
                Path::new("/input").join(name),
                name.into(),
                false,
                Facts::Unreadable("fixture metadata denied".into())
            )
        );
    }
    assert_eq!(rows.len(), 2);
}

#[test]
fn vanished_names_and_link_policies_match_canonical_observations() {
    let directory = Path::new("/input");
    for policy in [LinkPolicy::Follow, LinkPolicy::Defer, LinkPolicy::Own] {
        let read_names = || {
            [
                "file",
                "vanished",
                "locked",
                "link",
                "dangling",
                "loop",
                "unavailable",
            ]
            .into_iter()
            .map(|name| Ok(OsString::from(name)))
        };
        let own = |path: &Path| match path.file_name().unwrap().to_str().unwrap() {
            "vanished" => Err(io::Error::from(io::ErrorKind::NotFound)),
            "locked" => Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "own denied",
            )),
            "file" => Ok(observed(Kind::File, false)),
            _ => Ok(observed(Kind::Other, true)),
        };
        let followed = Cell::new(0);
        let target = |path: &Path| {
            followed.set(followed.get() + 1);
            match path.file_name().unwrap().to_str().unwrap() {
                "link" => Ok(observed(Kind::Directory, false)),
                "dangling" => Err(io::Error::from(io::ErrorKind::NotFound)),
                "loop" => Err(io::Error::from_raw_os_error(
                    rustix::io::Errno::LOOP.raw_os_error(),
                )),
                "unavailable" => Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "target unavailable",
                )),
                _ => panic!("only links may be followed"),
            }
        };
        let mut reader = Scripted::new(read_names(), own, target);
        let mut rows = Vec::new();
        assert_eq!(
            scan_with_reader(&mut reader, directory, policy, &mut || false, &mut |row| {
                rows.push(row);
                Ok(())
            })
            .unwrap(),
            ScanOutcome::Complete
        );
        assert_eq!(rows.len(), 6);
        assert!(rows.iter().all(|row| row.name != "vanished"));
        assert_eq!(rows[1].facts, Facts::Unreadable("own denied".into()));
        let mut canonical = Scripted::new(read_names(), own, target);
        let listing = files::list_detailed_with(&mut canonical, directory, &mut || false, policy)
            .unwrap()
            .unwrap();
        assert_eq!(rows, listing.entries);
        assert_eq!(
            followed.get(),
            if policy == LinkPolicy::Follow { 8 } else { 0 }
        );
        match policy {
            LinkPolicy::Follow => {
                assert_eq!(rows[2].kind, Kind::Directory);
                assert_eq!(rows[3].facts, Facts::Known);
                assert_eq!(rows[4].facts, Facts::Known);
                assert_eq!(
                    rows[5].facts,
                    Facts::Unreadable("target unavailable".into())
                );
            }
            LinkPolicy::Defer => assert!(rows[2..].iter().all(|row| row.facts == Facts::Pending)),
            LinkPolicy::Own => assert!(rows[2..]
                .iter()
                .all(|row| row.facts_known() && row.kind == Kind::Other && row.size == 27)),
        }
    }
}

#[test]
fn iterator_errors_after_emitted_rows_fail_the_scan() {
    for errno in [rustix::io::Errno::NOSPC, rustix::io::Errno::IO] {
        let expected = io::Error::from_raw_os_error(errno.raw_os_error());
        let read_names = names()
            .chain(std::iter::once(Err(io::Error::from_raw_os_error(
                errno.raw_os_error(),
            ))))
            .chain(std::iter::once_with(|| {
                panic!("enumeration continued after an error")
            }));
        let mut rows = Vec::new();
        let inspected = Cell::new(0);
        let mut reader = Scripted::new(
            read_names,
            |_| {
                inspected.set(inspected.get() + 1);
                Ok(observed(Kind::File, false))
            },
            |_| panic!("ordinary files never stat"),
        );
        let error = scan_with_reader(
            &mut reader,
            Path::new("/input"),
            LinkPolicy::Follow,
            &mut || false,
            &mut |row| {
                rows.push(row);
                Ok(())
            },
        )
        .unwrap_err();
        // No Complete was returned: the owner discards the rows it was given.
        assert_eq!((rows.len(), inspected.get()), (2, 2));
        assert_eq!(error.raw_os_error(), Some(errno.raw_os_error()));
        assert_eq!(error.kind(), expected.kind());
        assert_eq!(error.to_string(), expected.to_string());
    }
}

#[test]
fn shared_observations_let_detailed_collector_retain_errors_and_continue() {
    let mut reader = Scripted::new(
        [
            Ok(OsString::from("first")),
            Err(io::Error::from_raw_os_error(
                rustix::io::Errno::IO.raw_os_error(),
            )),
            Ok(OsString::from("second")),
        ]
        .into_iter(),
        |_| Ok(observed(Kind::File, false)),
        |_| panic!("ordinary files never stat"),
    );
    let mut rows = Vec::new();
    let mut errors = Vec::new();
    assert_eq!(
        observe_with(
            &mut reader,
            Path::new("/input"),
            LinkPolicy::Follow,
            &mut || false,
            &mut |entry| {
                match entry {
                    Ok(row) => rows.push(row),
                    Err(error) => errors.push(error),
                }
                Ok(())
            }
        )
        .unwrap(),
        ScanOutcome::Complete
    );
    assert_eq!(
        rows.iter().map(|row| row.name.as_str()).collect::<Vec<_>>(),
        ["first", "second"]
    );
    assert_eq!(errors.len(), 1);
    assert_eq!(
        errors[0].raw_os_error(),
        Some(rustix::io::Errno::IO.raw_os_error())
    );
}

#[test]
fn cancellation_before_open_and_after_enumeration_prevents_metadata_and_callbacks() {
    let fixture = Fixture::new("cancel-enumeration");
    assert_eq!(
        scan_observed(&fixture.0.join("absent"), &mut || true, &mut |_| panic!(
            "no callback"
        ))
        .unwrap(),
        ScanOutcome::Cancelled
    );
    assert_eq!(
        scan_observed(&fixture.0.join("absent"), &mut || false, &mut |_| panic!(
            "no callback"
        ))
        .unwrap_err()
        .kind(),
        io::ErrorKind::NotFound
    );
    // This also checks EOF and an unreadable name: cancellation wins before
    // the observation could be emitted or Complete returned.
    for result in [
        Some(Ok(OsString::from("first"))),
        Some(Err(io::Error::from(io::ErrorKind::Other))),
        None,
    ] {
        let cancelled = Rc::new(Cell::new(false));
        let during_next = cancelled.clone();
        let mut result = result;
        let read_names = std::iter::from_fn(move || {
            during_next.set(true);
            result.take()
        });
        let mut reader = Scripted::new(
            read_names,
            |_| panic!("no lstat after cancellation"),
            |_| panic!("no stat"),
        );
        assert_eq!(
            scan_with_reader(
                &mut reader,
                Path::new("/input"),
                LinkPolicy::Follow,
                &mut || cancelled.get(),
                &mut |_| panic!("no callback")
            )
            .unwrap(),
            ScanOutcome::Cancelled
        );
    }
}

#[test]
fn cancellation_during_metadata_stops_before_emitting_or_reading_next_entry() {
    for during_target in [false, true] {
        let cancelled = Cell::new(false);
        let enumerated = Rc::new(Cell::new(0));
        let count_next = enumerated.clone();
        let read_names = names().inspect(move |_| count_next.set(count_next.get() + 1));
        let reads = Cell::new(0);
        let mut reader = Scripted::new(
            read_names,
            |_| {
                reads.set(reads.get() + 1);
                if !during_target {
                    cancelled.set(true);
                }
                Ok(observed(Kind::Other, true))
            },
            |_| {
                assert!(during_target, "cancellation after lstat must prevent stat");
                reads.set(reads.get() + 1);
                cancelled.set(true);
                Ok(observed(Kind::File, false))
            },
        );
        assert_eq!(
            scan_with_reader(
                &mut reader,
                Path::new("/input"),
                LinkPolicy::Follow,
                &mut || cancelled.get(),
                &mut |_| panic!("no partial row")
            )
            .unwrap(),
            ScanOutcome::Cancelled
        );
        assert_eq!(
            (reads.get(), enumerated.get()),
            (if during_target { 2 } else { 1 }, 1)
        );
    }
    let fixture = Fixture::new("cancel-detailed");
    assert!(
        files::list_observed(&fixture.0, &mut || true, LinkPolicy::Follow)
            .unwrap()
            .is_none()
    );
}

#[test]
fn consumer_cancellation_or_error_stops_before_more_enumeration_and_metadata() {
    for fail in [false, true] {
        let cancelled = Cell::new(false);
        let enumerated = Rc::new(Cell::new(0));
        let count_next = enumerated.clone();
        let read_names = names().inspect(move |_| count_next.set(count_next.get() + 1));
        let reads = Cell::new(0);
        let emitted = Cell::new(0);
        let mut reader = Scripted::new(
            read_names,
            |_| {
                reads.set(reads.get() + 1);
                Ok(observed(Kind::File, false))
            },
            |_| panic!("ordinary files never stat"),
        );
        let result = scan_with_reader(
            &mut reader,
            Path::new("/input"),
            LinkPolicy::Follow,
            &mut || cancelled.get(),
            &mut |_| {
                emitted.set(emitted.get() + 1);
                if fail {
                    Err(io::Error::new(
                        io::ErrorKind::StorageFull,
                        "fixture consumer failed",
                    ))
                } else {
                    cancelled.set(true);
                    Ok(())
                }
            },
        );
        if fail {
            let error = result.unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::StorageFull);
            assert_eq!(error.to_string(), "fixture consumer failed");
        } else {
            assert_eq!(result.unwrap(), ScanOutcome::Cancelled);
        }
        assert_eq!((enumerated.get(), reads.get(), emitted.get()), (1, 1, 1));
    }
}

#[test]
fn scanner_streams_every_complete_row() {
    let fixture = Fixture::new("snapshot");
    let directory = fixture.0.join("input");
    fs::create_dir(&directory).unwrap();
    for index in (0..37).rev() {
        seeddesk_atomic_file::write(directory.join(format!("file{index}")), [index]).unwrap();
    }
    let mut rows = Vec::new();
    assert_eq!(
        scan_observed(&directory, &mut || false, &mut |row| {
            rows.push(row);
            Ok(())
        })
        .unwrap(),
        ScanOutcome::Complete
    );
    assert_eq!(sorted(rows), sorted(files::list(&directory).unwrap()));
}
