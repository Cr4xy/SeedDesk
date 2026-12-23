use super::*;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Cursor;
use std::os::unix::ffi::OsStringExt;

fn entry(path: &Path, kind: Kind, link: bool) -> Entry {
    Entry {
        path: path.into(),
        name: path.file_name().unwrap().to_string_lossy().into_owned(),
        kind,
        link,
        size: 1,
        total: None,
        modified: None,
        preview_revision: None,
        executable: false,
        facts: if link { Facts::Pending } else { Facts::Known },
    }
}

#[derive(Default)]
struct Fake {
    root: PathBuf,
    folders: BTreeMap<PathBuf, Vec<DirItem>>,
    entries: BTreeMap<PathBuf, Entry>,
    unreadable: BTreeSet<PathBuf>,
    read_error: BTreeSet<PathBuf>,
    boundaries: BTreeSet<PathBuf>,
    vanished: BTreeSet<PathBuf>,
    texts: BTreeMap<PathBuf, Vec<u8>>,
    opened: Vec<PathBuf>,
    inspected: Vec<PathBuf>,
    read_bytes: Vec<(PathBuf, usize)>,
}

impl Fake {
    fn new(root: &str) -> Self {
        Self {
            root: PathBuf::from(root),
            ..Self::default()
        }
    }
    fn add(&mut self, path: &str, kind: Kind, link: bool) {
        self.add_path(Path::new(path), kind, link);
    }
    fn add_path(&mut self, path: &Path, kind: Kind, link: bool) {
        let dir_kind = if link {
            DirEntryKind::Symlink
        } else {
            match kind {
                Kind::Directory => DirEntryKind::Directory,
                Kind::File => DirEntryKind::File,
                Kind::Other => DirEntryKind::Other,
            }
        };
        let rel_parent = path
            .parent()
            .unwrap()
            .strip_prefix(&self.root)
            .unwrap()
            .to_path_buf();
        self.folders.entry(rel_parent).or_default().push(DirItem {
            name: path.file_name().unwrap().into(),
            kind: dir_kind,
        });
        let rel = path.strip_prefix(&self.root).unwrap().to_path_buf();
        self.entries.insert(rel.clone(), entry(path, kind, link));
        if kind == Kind::Directory && !link {
            self.folders.entry(rel).or_default();
        }
    }
}

impl Source for Fake {
    type Cursor = (PathBuf, usize);

    fn open_dir(&mut self, rel_dir: &Path) -> Result<Self::Cursor, AccessError> {
        let full = self.logical_path(rel_dir);
        self.opened.push(full.clone());
        if self.vanished.contains(&full) {
            return Err(AccessError::NotFound);
        }
        if self.unreadable.contains(&full) {
            return Err(AccessError::Other("Permission denied".into()));
        }
        Ok((rel_dir.to_path_buf(), 0))
    }

    fn next(&mut self, c: &mut Self::Cursor) -> Option<Result<DirItem, Problem>> {
        let full = self.logical_path(&c.0);
        if self.read_error.remove(&full) {
            return Some(Err("Directory read failed".into()));
        }
        let item = self.folders.get(&c.0)?.get(c.1)?.clone();
        c.1 += 1;
        Some(Ok(item))
    }

    fn entry(
        &mut self,
        _: &Self::Cursor,
        rel_path: &Path,
        _: &OsStr,
    ) -> Result<Entry, AccessError> {
        let full = self.logical_path(rel_path);
        self.inspected.push(full.clone());
        if self.vanished.contains(&full) {
            return Err(AccessError::NotFound);
        }
        self.entries
            .get(rel_path)
            .cloned()
            .ok_or_else(|| AccessError::Other("Metadata read failed".into()))
    }

    fn boundary(&self, rel_path: &Path) -> bool {
        self.boundaries.contains(&self.logical_path(rel_path))
    }

    fn logical_path(&self, rel_path: &Path) -> PathBuf {
        if rel_path.as_os_str().is_empty() {
            self.root.clone()
        } else {
            self.root.join(rel_path)
        }
    }

    fn check_contents(
        &mut self,
        _: &Self::Cursor,
        rel_path: &Path,
        _: &OsStr,
        query: &Query,
        limit: usize,
    ) -> Result<ContentCheck, AccessError> {
        let full = self.logical_path(rel_path);
        self.opened.push(full.clone());
        let text = self
            .texts
            .get(&full)
            .ok_or_else(|| AccessError::Other("Permission denied".into()))?;
        let mut cursor = Cursor::new(text.as_slice());
        let matched = stream_matches_query(&mut cursor, query, limit)
            .map_err(|e| AccessError::Other(e.to_string().into()))?;
        let bytes = match matched {
            StreamMatch::NotText { bytes }
            | StreamMatch::Found { bytes }
            | StreamMatch::NotFound { bytes } => bytes,
        };
        self.read_bytes.push((full.clone(), bytes));
        match matched {
            StreamMatch::NotText { bytes } => Ok(ContentCheck::NotText { bytes }),
            StreamMatch::NotFound { bytes } => Ok(ContentCheck::NotFound { bytes }),
            StreamMatch::Found { bytes } => Ok(ContentCheck::Found {
                entry: self.entries[rel_path].clone(),
                bytes,
            }),
        }
    }

    fn recheck_contents(&mut self, path: &Path, query: &Query, limit: usize) -> bool {
        let Some(text) = self.texts.get(path) else {
            return false;
        };
        let mut cursor = Cursor::new(text.as_slice());
        matches!(
            stream_matches_query(&mut cursor, query, limit),
            Ok(StreamMatch::Found { .. })
        )
    }
}

fn drain<S: Source>(walk: &mut Walker<S>) -> (Vec<Entry>, Coverage) {
    let mut found = Vec::new();
    loop {
        let batch = walk.step(&mut || false).unwrap();
        assert!(batch.entries.len() <= BATCH_SIZE);
        found.extend(batch.entries);
        if batch.complete {
            return (found, batch.coverage);
        }
    }
}

#[test]
fn bfs_order_returns_shallow_matches_before_deep_ones_and_preserves_raw_names() {
    let mut source = Fake::new("/root");
    source.add("/root/a", Kind::Directory, false);
    source.add("/root/a/deep", Kind::Directory, false);
    source.add("/root/a/deep/report-deep.txt", Kind::File, false);
    source.add("/root/b", Kind::Directory, false);
    source.add("/root/b/report-level1.txt", Kind::File, false);
    source.add("/root/report-level0.txt", Kind::File, false);
    let raw = Path::new("/root").join(OsString::from_vec(b".report-\xff".to_vec()));
    source.add_path(&raw, Kind::File, false);

    let mut options = Options::names(Query::new("report"));
    options.show_hidden = true;
    let mut walk = Walker::new(source, options).unwrap();
    let (found, coverage) = drain(&mut walk);
    let names: Vec<_> = found.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names[0], "report-level0.txt");
    assert!(names[1].starts_with(".report-"));
    assert_eq!(names[2], "report-level1.txt");
    assert_eq!(names[3], "report-deep.txt");
    assert!(found.iter().any(|e| e.path == raw));
    assert_eq!(coverage.matches, 4);
}

#[test]
fn hidden_folders_are_skipped_by_default_and_entered_on_show_hidden_or_dot_query() {
    let mut source = Fake::new("/root");
    source.add("/root/.cache", Kind::Directory, false);
    source.add("/root/.cache/report.txt", Kind::File, false);
    source.add("/root/.env", Kind::File, false);
    source.add("/root/docs", Kind::Directory, false);
    source.add("/root/docs/report.txt", Kind::File, false);

    let mut walk = Walker::new(source, Options::names(Query::new("report"))).unwrap();
    let (found, _) = drain(&mut walk);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].path, Path::new("/root/docs/report.txt"));
    assert!(!walk.source.opened.contains(&PathBuf::from("/root/.cache")));

    let mut source = Fake::new("/root");
    source.add("/root/.cache", Kind::Directory, false);
    source.add("/root/.cache/.env.local", Kind::File, false);
    source.add("/root/.env", Kind::File, false);
    let mut walk = Walker::new(source, Options::names(Query::new(".env"))).unwrap();
    let (found, _) = drain(&mut walk);
    assert_eq!(found.len(), 2);
}

#[test]
fn non_matching_files_are_not_statted_thanks_to_d_type_prefilter() {
    let mut source = Fake::new("/root");
    for n in 0..50 {
        source.add(&format!("/root/other-{n}.txt"), Kind::File, false);
    }
    source.add("/root/target.txt", Kind::File, false);
    let mut walk = Walker::new(source, Options::names(Query::new("target"))).unwrap();
    let (found, _) = drain(&mut walk);
    assert_eq!(found.len(), 1);
    assert_eq!(walk.source.inspected, [PathBuf::from("/root/target.txt")]);
}

#[test]
fn links_mounts_vanished_and_errors_have_explicit_coverage_without_following() {
    let mut source = Fake::new("/root");
    for (path, kind, link) in [
        ("/root/a", Kind::Directory, false),
        ("/root/a/loop", Kind::Directory, true),
        ("/root/dangling", Kind::Other, true),
        ("/root/bind", Kind::Directory, false),
        ("/root/locked", Kind::Directory, false),
        ("/root/broken", Kind::Directory, false),
        ("/root/gone.txt", Kind::File, false),
    ] {
        source.add(path, kind, link);
    }
    source.boundaries.insert("/root/bind".into());
    source.unreadable.insert("/root/locked".into());
    source.read_error.insert("/root/broken".into());
    source.vanished.insert("/root/gone.txt".into());
    source
        .folders
        .get_mut(Path::new(""))
        .unwrap()
        .push(DirItem {
            name: "lost-metadata".into(),
            kind: DirEntryKind::File,
        });
    let mut walk = Walker::new(source, Options::names(Query::new(""))).unwrap();
    let (_, coverage) = drain(&mut walk);
    assert_eq!(coverage.skipped, 1);
    // locked (open_dir) + broken (read_error) + lost-metadata (entry err);
    // vanished ENOENT is silently ignored and does not count as unreadable.
    assert_eq!(coverage.unreadable, 3);
    assert!(!walk.source.inspected.contains(&PathBuf::from("/root/bind")));
    for p in ["/root/a/loop", "/root/dangling", "/root/bind"] {
        assert!(!walk.source.opened.contains(&PathBuf::from(p)));
    }
}

#[test]
fn no_match_work_yields_progress_and_cancellation_drops_cursor_and_queue() {
    let mut source = Fake::new("/root");
    for n in 0..(PROGRESS_WORK + 10) {
        source.add(&format!("/root/file-{n}"), Kind::File, false);
    }
    let mut walk = Walker::new(source, Options::names(Query::new("absent"))).unwrap();
    let batch = walk.step(&mut || false).unwrap();
    assert!(batch.entries.is_empty());
    assert!(!batch.complete);
    assert_eq!(batch.coverage.examined, PROGRESS_WORK as u64);

    let mut calls = 0;
    assert!(walk
        .step(&mut || {
            calls += 1;
            calls == 3
        })
        .is_none());
    assert!(walk.current.is_none());
    assert!(walk.queue.is_empty());
}

struct Deep(usize);
impl Source for Deep {
    type Cursor = (usize, bool);
    fn open_dir(&mut self, rel_dir: &Path) -> Result<Self::Cursor, AccessError> {
        Ok((rel_dir.components().count(), false))
    }
    fn next(&mut self, c: &mut Self::Cursor) -> Option<Result<DirItem, Problem>> {
        if c.1 || c.0 == self.0 {
            return None;
        }
        c.1 = true;
        Some(Ok(DirItem {
            name: "d".into(),
            kind: DirEntryKind::Directory,
        }))
    }
    fn entry(
        &mut self,
        _: &Self::Cursor,
        rel_path: &Path,
        _: &OsStr,
    ) -> Result<Entry, AccessError> {
        Ok(entry(&self.logical_path(rel_path), Kind::Directory, false))
    }
    fn boundary(&self, _: &Path) -> bool {
        false
    }
    fn logical_path(&self, rel_path: &Path) -> PathBuf {
        Path::new("/").join(rel_path)
    }
}

#[test]
fn deep_traversal_is_iterative_and_has_no_depth_cutoff() {
    let mut walk = Walker::new(Deep(4096), Options::names(Query::new("d"))).unwrap();
    let (found, _) = drain(&mut walk);
    assert_eq!(found.len(), 4096);
}

#[test]
fn mount_table_rejects_unsupported_roots_and_marks_same_device_bind_boundaries() {
    let mounts = crate::filesystem_scope::MountTable::from_bytes(b"1 0 8:1 / / rw - ext4 /dev/test rw\n2 1 8:1 /else /root/bind rw - ext4 /dev/test rw\n3 1 0:2 / /remote rw - fuse.sshfs source rw\n4 1 0:3 / /auto rw - autofs source rw\n").unwrap();
    assert!(mounts.is_boundary(Path::new("/root/bind"), 1));
    assert!(Local::with_mounts(Path::new("/remote"), mounts).is_err());
    let mounts =
        crate::filesystem_scope::MountTable::from_bytes(b"1 0 0:1 / / rw - proc proc rw\n")
            .unwrap();
    assert!(Local::with_mounts(Path::new("/"), mounts).is_err());
}

#[test]
fn root_mount_observations_refuse_missing_or_changed_mounts_before_descent() {
    let mounts = crate::filesystem_scope::MountTable::from_bytes(
        b"1 0 8:1 / / rw - ext4 /dev/test rw\n2 1 8:1 /else /root/bind rw - ext4 /dev/test rw\n",
    )
    .unwrap();
    let local = Local::with_mounts(Path::new("/root/bind"), mounts).unwrap();
    assert!(local.checked_mount(Path::new("/root"), Some(1)).is_ok());
    assert!(local
        .checked_mount(Path::new("/root/bind"), Some(2))
        .is_ok());
    assert!(local
        .checked_mount(Path::new("/root/bind"), Some(1))
        .is_err());
    assert!(local.checked_mount(Path::new("/root"), Some(99)).is_err());
    assert!(local.checked_mount(Path::new("/root"), None).is_err());
}

#[test]
fn real_descriptor_walk_keeps_raw_names_and_dangling_links_without_entering_them() {
    let tree = crate::test_support::Directory::new("filename-walk");
    let raw = tree.join(OsString::from_vec(b"name-\xff".to_vec()));
    seeddesk_atomic_file::write(&raw, b"x").unwrap();
    std::fs::create_dir(tree.join("folder")).unwrap();
    std::os::unix::fs::symlink("..", tree.join("folder/loop")).unwrap();
    std::os::unix::fs::symlink("missing", tree.join("dangling")).unwrap();
    let mut walk = start(tree.path.clone(), Options::names(Query::new(""))).unwrap();
    let batch = walk.step(&mut || false).unwrap();
    assert!(batch.complete, "{batch:?}");
    assert_eq!(batch.coverage.unreadable, 0, "{batch:?}");
    assert_eq!(batch.entries.len(), 4);
    assert!(batch.entries.iter().any(|e| e.path == raw));
    assert_eq!(batch.entries.iter().filter(|e| e.link).count(), 2);
    assert!(batch
        .entries
        .iter()
        .filter(|e| e.link)
        .all(|e| e.facts == Facts::Pending));
    assert!(batch
        .entries
        .iter()
        .find(|e| e.path == raw)
        .unwrap()
        .preview_revision
        .is_some());
}

#[test]
fn symlinked_search_root_resolves_once_while_links_below_stay_unfollowed() {
    let tree = crate::test_support::Directory::new("symlink-root");
    let target = tree.join("real");
    let alias = tree.join("alias");
    std::fs::create_dir_all(target.join("sub")).unwrap();
    seeddesk_atomic_file::write(target.join("sub/invoice.txt"), b"hello").unwrap();
    std::os::unix::fs::symlink(&target, &alias).unwrap();
    // A loop link inside the target must still not be entered.
    std::os::unix::fs::symlink("..", target.join("sub/loop")).unwrap();

    let mut walk = start(alias.clone(), Options::names(Query::new("invoice"))).unwrap();
    let batch = walk.step(&mut || false).unwrap();
    assert!(batch.complete);
    assert_eq!(batch.entries.len(), 1);
    // Logical root is preserved for display & navigation.
    assert_eq!(batch.entries[0].path, alias.join("sub/invoice.txt"));
    assert_eq!(batch.coverage.links, 1);
}

#[test]
fn matching_uses_only_the_filename_and_the_shared_spelling_rules() {
    let mut source = Fake::new("/root");
    source.add("/root/cafe-parent", Kind::Directory, false);
    source.add("/root/cafe-parent/notes.txt", Kind::File, false);
    source.add("/root/Café-Wi-Fi.txt", Kind::File, false);
    let mut walk = Walker::new(source, Options::names(Query::new("cafe wifi"))).unwrap();
    let (found, _) = drain(&mut walk);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].name, "Café-Wi-Fi.txt");
}

#[test]
fn content_search_matches_name_or_text_probes_8k_first_and_never_opens_private_files() {
    let mut source = Fake::new("/root");
    let mut big_binary = vec![b'a'; 100_000];
    big_binary[10] = 0;
    for (path, text) in [
        ("/root/Plan.txt", &b"The Caf\xc3\xa9 budget for May"[..]),
        ("/root/cafe-budget-name.txt", b"unrelated text"),
        ("/root/other.txt", b"nothing here"),
        ("/root/picture.png", big_binary.as_slice()),
        ("/root/id_rsa", b"cafe budget"),
        ("/root/locked.txt", b""),
    ] {
        source.add(path, Kind::File, false);
        if path != "/root/locked.txt" {
            source.texts.insert(path.into(), text.to_vec());
        }
    }
    source.add("/root/cafe-budget", Kind::Directory, false);
    source.add("/root/link.txt", Kind::File, true);

    let options = Options {
        query: Query::new("  cafe BUDGET "),
        include_contents: true,
        show_hidden: false,
        kinds: Filter::everything(),
    };
    let mut walk = Walker::new(source, options).unwrap();
    let (found, coverage) = drain(&mut walk);
    let names: Vec<_> = found.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["Plan.txt", "cafe-budget-name.txt", "cafe-budget"]);
    // Filename match `cafe-budget-name.txt` did not even need to be opened for contents.
    assert!(!walk
        .source
        .opened
        .contains(&PathBuf::from("/root/cafe-budget-name.txt")));
    assert!(!walk.source.opened.contains(&PathBuf::from("/root/id_rsa")));
    assert!(!walk
        .source
        .opened
        .contains(&PathBuf::from("/root/link.txt")));
    // Binary file stopped after TEXT_PROBE (8 KiB) instead of reading 100 KiB.
    let bin_bytes = walk
        .source
        .read_bytes
        .iter()
        .find(|(p, _)| p == Path::new("/root/picture.png"))
        .unwrap()
        .1;
    assert_eq!(bin_bytes, TEXT_PROBE);
    assert_eq!(coverage.read, 2);
    assert_eq!(coverage.not_text, 1);
    assert_eq!(coverage.withheld, 1);
    assert_eq!(coverage.unreadable, 1);
}

#[test]
fn kinds_filter_applies_inside_the_walker_before_stat_or_content_reads() {
    let mut source = Fake::new("/root");
    source.add("/root/photo.png", Kind::File, false);
    source.add("/root/notes.txt", Kind::File, false);
    source.add("/root/sub", Kind::Directory, false);
    source.add("/root/sub/pic.png", Kind::File, false);
    source
        .texts
        .insert("/root/notes.txt".into(), b"photo".to_vec());

    let options = Options {
        query: Query::new("p"),
        include_contents: true,
        show_hidden: false,
        kinds: Filter::named("Images", ["png"]),
    };
    let mut walk = Walker::new(source, options).unwrap();
    let (found, coverage) = drain(&mut walk);
    let names: Vec<_> = found.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["photo.png", "pic.png"]);
    assert_eq!(coverage.matches, 2);
    assert!(!walk
        .source
        .opened
        .contains(&PathBuf::from("/root/notes.txt")));
    assert!(!walk
        .source
        .inspected
        .contains(&PathBuf::from("/root/notes.txt")));
}

#[test]
fn chunked_content_matching_finds_words_spanning_chunk_boundaries() {
    let mut data = vec![b'x'; CONTENT_CHUNK + TEXT_PROBE - 3];
    data.extend_from_slice(b"harbour");
    data.extend_from_slice(b" trailing text");
    let mut cursor = Cursor::new(data.as_slice());
    let matched = stream_matches_query(&mut cursor, &Query::new("harbour"), CONTENT_BYTES).unwrap();
    assert!(matches!(matched, StreamMatch::Found { .. }));
}

#[test]
fn a_window_moved_on_never_starts_inside_a_character() {
    let text = "aé漢🚢z".as_bytes();
    let starts: Vec<usize> = (0..=text.len())
        .map(|at| character_start(text, at))
        .collect();
    assert_eq!(starts, [0, 1, 1, 3, 3, 3, 6, 6, 6, 6, 10, 11]);
    // Bytes that are no text at all still move on.
    assert_eq!(character_start(&[0x80; 9], 8), 8);

    // However the characters fall against the chunks, the word is found.
    for shift in 0..8 {
        for filler in ["é", "漢", "🚢"] {
            let mut data = vec![b'x'; shift];
            while data.len() < CONTENT_CHUNK + TEXT_PROBE - 5 {
                data.extend_from_slice(filler.as_bytes());
            }
            data.extend_from_slice("漢字船舶 ".as_bytes());
            data.extend_from_slice(filler.repeat(9).as_bytes());
            let mut cursor = Cursor::new(data.as_slice());
            let matched =
                stream_matches_query(&mut cursor, &Query::new("漢字船舶"), CONTENT_BYTES).unwrap();
            assert!(
                matches!(matched, StreamMatch::Found { .. }),
                "{shift} {filler}"
            );
        }
    }
}

#[test]
fn options_refines_only_when_strictly_narrower() {
    let a = Options::names(Query::new("rech"));
    let b = Options::names(Query::new("rechn"));
    let c = Options::names(Query::new("rech 2026"));
    let shorter = Options::names(Query::new("rec"));
    let dot = Options::names(Query::new("rech .env"));
    let contents = Options {
        include_contents: true,
        ..b.clone()
    };
    assert!(b.refines(&a));
    assert!(c.refines(&a));
    assert!(!shorter.refines(&a));
    assert!(!dot.refines(&a));
    assert!(!contents.refines(&a));
}

#[test]
fn a_real_search_inside_files_reads_through_the_walk_descriptors() {
    let tree = crate::test_support::Directory::new("content-walk");
    std::fs::create_dir(tree.join("deeper")).unwrap();
    seeddesk_atomic_file::write(tree.join("deeper/notes.md"), b"meet at the harbour").unwrap();
    seeddesk_atomic_file::write(tree.join("todo.md"), b"buy bread").unwrap();
    std::os::unix::fs::symlink("deeper/notes.md", tree.join("linked.md")).unwrap();
    let options = Options {
        query: Query::new("Harbour"),
        include_contents: true,
        show_hidden: false,
        kinds: Filter::everything(),
    };
    let mut walk = start(tree.path.clone(), options).unwrap();
    let batch = walk.step(&mut || false).unwrap();
    assert!(batch.complete, "{batch:?}");
    let names: Vec<_> = batch.entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["notes.md"], "{batch:?}");
    assert_eq!(batch.coverage.read, 2, "{batch:?}");
    assert_eq!(batch.coverage.unreadable, 0, "{batch:?}");
}

#[test]
fn a_refused_search_root_is_told_in_the_current_language_whenever_it_is_shown() {
    use crate::regional::{self, Language, Preferences};
    let Err(problem) = start("relative/folder".into(), Options::names(Query::new("x"))) else {
        panic!("a relative root is refused");
    };
    assert_eq!(
        problem.display(),
        "Choose an absolute local folder path without '..'."
    );
    let german = Preferences {
        language: Language::German,
        ..Preferences::default()
    };
    regional::with_preferences(&german, || {
        assert_eq!(
            problem.display(),
            "Wählen Sie einen absoluten lokalen Ordnerpfad ohne „..“."
        );
    });
}
