use super::*;
use crate::files::{self, CopyPlans};
use crate::moving::{move_resolved, Moved};
use crate::recovery::History;
use crate::test_support::isolated_test;
use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::AtomicBool;

fn put(path: impl AsRef<Path>, bytes: &str) {
    fs::create_dir_all(path.as_ref().parent().unwrap()).unwrap();
    seeddesk_atomic_file::write(path.as_ref(), bytes).unwrap();
}

fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path.as_ref()).unwrap()
}

fn names(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn trashed() -> Vec<String> {
    let files = crate::homes::Home::Data
        .of_session()
        .unwrap()
        .join("Trash/files");
    if files.exists() {
        names(&files)
    } else {
        Vec::new()
    }
}

const ONE: fn(Choice) -> Option<Answer> = |choice| Some(Answer { choice, all: false });
const ALL: fn(Choice) -> Option<Answer> = |choice| Some(Answer { choice, all: true });

/// Runs one operation with prepared answers and hands back every question it put.
struct Desk {
    history: History,
    asked: Vec<Conflict>,
    skipped: usize,
}

impl Desk {
    fn new() -> Self {
        Self {
            history: History::default(),
            asked: Vec::new(),
            skipped: 0,
        }
    }

    fn run<T>(
        &mut self,
        operation: Operation,
        answers: impl IntoIterator<Item = Option<Answer>>,
        work: impl FnOnce(&mut Resolver<'_>, &mut Journal<'_>) -> T,
    ) -> T {
        let mut answers: VecDeque<_> = answers.into_iter().collect();
        let mut asked = Vec::new();
        let mut ask = |conflict: &Conflict| {
            asked.push(conflict.clone());
            answers
                .pop_front()
                .expect("one question more than expected")
        };
        let mut resolver = Resolver::new(operation, &mut ask);
        let mut journal = Journal::new(&mut self.history);
        let result = work(&mut resolver, &mut journal);
        journal.finish();
        self.skipped = resolver.skipped;
        assert!(answers.is_empty(), "an answer nobody asked for");
        self.asked = asked;
        result
    }

    fn copy(
        &mut self,
        source: &Path,
        into: &Path,
        answers: impl IntoIterator<Item = Option<Answer>>,
    ) -> Result<Option<PathBuf>, Presented> {
        self.run(Operation::Copy, answers, |resolver, journal| {
            files::copy_resolved(
                source,
                into,
                &mut |_| true,
                &mut CopyPlans::default(),
                resolver,
                journal,
            )
            .map(|finished| finished.map(|finished| finished.destination))
        })
    }

    fn shift(
        &mut self,
        source: &Path,
        into: &Path,
        answers: impl IntoIterator<Item = Option<Answer>>,
    ) -> Result<Moved, Presented> {
        self.run(Operation::Move, answers, |resolver, journal| {
            move_resolved(source, into, resolver, journal, &AtomicBool::new(false))
        })
    }

    fn undo(&mut self) -> usize {
        self.history.undo(|_, _| ()).unwrap()
    }
}

fn side(kind: Kind) -> Side {
    Side {
        path: "/x".into(),
        kind,
        size: None,
        modified: None,
    }
}

#[test]
fn kept_answers_stay_with_their_kind_of_conflict_and_never_do_what_is_not_offered() {
    let conflict = |source, existing, replacement| Conflict {
        operation: Operation::Copy,
        can_merge: source == Kind::Directory && existing == Kind::Directory,
        source: side(source),
        existing: side(existing),
        replacement,
        more: true,
    };
    let folders = conflict(Kind::Directory, Kind::Directory, Replacement::ToTrash);
    let file = conflict(Kind::File, Kind::File, Replacement::ToTrash);
    let link = conflict(Kind::Link, Kind::File, Replacement::ToTrash);
    let mixed = conflict(Kind::File, Kind::Directory, Replacement::ToTrash);
    let no_trash = conflict(Kind::File, Kind::File, Replacement::NoTrash);
    let mut answers = VecDeque::from([
        ALL(Choice::Merge),
        ALL(Choice::Replace),
        ONE(Choice::Skip),
        // Replace was not offered here; taking it for an answer would lose a file.
        ONE(Choice::Replace),
        None,
    ]);
    let mut asked = 0;
    let mut ask = |_: &Conflict| {
        asked += 1;
        answers.pop_front().unwrap()
    };
    let mut resolver = Resolver::new(Operation::Copy, &mut ask);
    let expected = [
        (&folders, Some(Choice::Merge)),
        (&folders, Some(Choice::Merge)),
        (&file, Some(Choice::Replace)),
        (&link, Some(Choice::Replace)),
        (&mixed, Some(Choice::Skip)),
        (&no_trash, Some(Choice::Skip)),
        (&file, Some(Choice::Replace)),
        (&mixed, None),
    ];
    for (conflict, choice) in expected {
        assert_eq!(resolver.resolve(conflict), choice, "{conflict:?}");
    }
    assert_eq!(resolver.skipped, 2);
    assert_eq!(asked, 5);
    assert_eq!(
        Resolver::unasked(Operation::Copy).resolve(&file),
        Some(Choice::KeepBoth)
    );
}

#[test]
fn a_copy_skips_keeps_both_or_replaces_and_undo_brings_back_what_stood_there() {
    let Some(environment) = isolated_test("conflict-copy") else {
        return;
    };
    let (from, into) = (environment.home.join("from"), environment.home.join("into"));
    put(from.join("a.txt"), "new");
    put(into.join("a.txt"), "old");
    let source = from.join("a.txt");
    let mut desk = Desk::new();

    assert_eq!(
        desk.copy(&source, &into, [ONE(Choice::Skip)]).unwrap(),
        None
    );
    assert_eq!(
        (read(into.join("a.txt")).as_str(), desk.skipped),
        ("old", 1)
    );
    let asked = &desk.asked[0];
    assert_eq!(asked.operation, Operation::Copy);
    assert_eq!((&asked.source.path, asked.source.size), (&source, Some(3)));
    assert_eq!(asked.existing.path, into.join("a.txt"));
    assert!(asked.trash_available_for_replace() && !asked.can_merge && !asked.more);
    assert!(!desk.history.available());

    let both = desk.copy(&source, &into, [ONE(Choice::KeepBoth)]).unwrap();
    assert_eq!(both, Some(into.join("a (copy).txt")));
    assert!(!desk.history.available(), "nothing was put aside");
    fs::remove_file(both.unwrap()).unwrap();

    let replaced = desk.copy(&source, &into, [ONE(Choice::Replace)]).unwrap();
    assert_eq!(replaced, Some(into.join("a.txt")));
    assert_eq!(read(into.join("a.txt")), "new");
    assert_eq!(names(&into), ["a.txt"], "no stage is left");
    assert_eq!(trashed(), ["a.txt"]);
    assert_eq!(desk.undo(), 1);
    assert_eq!(read(into.join("a.txt")), "old");
    assert_eq!(read(&source), "new");
    assert_eq!(names(&into), ["a.txt"]);

    // A copy in its own folder never meets itself, whatever way leads there.
    let alias = environment.home.join("alias");
    std::os::unix::fs::symlink(&from, &alias).unwrap();
    for folder in [&from, &alias] {
        let copied = desk.copy(&source, folder, []).unwrap().unwrap();
        assert_eq!(read(copied), "new");
    }
    assert_eq!(names(&from), ["a (copy 2).txt", "a (copy).txt", "a.txt"]);

    // Stopping at the question changes nothing.
    assert!(desk
        .copy(&source, &into, [None])
        .unwrap_err()
        .text
        .contains("Copy cancelled"));
    assert_eq!(
        (read(into.join("a.txt")).as_str(), names(&into).len()),
        ("old", 1)
    );
}

#[test]
fn a_copied_folder_merges_replaces_and_is_undone_whole() {
    let Some(environment) = isolated_test("conflict-copy-folder") else {
        return;
    };
    let (from, into) = (environment.home.join("from"), environment.home.join("into"));
    for (path, words) in [
        ("album/one", "new one"),
        ("album/fresh/leaf", "new leaf"),
        ("album/deep/two", "new two"),
        ("album/deep/three", "new three"),
        ("album/shape", "a file now"),
    ] {
        put(from.join(path), words);
    }
    for (path, words) in [
        ("album/one", "old one"),
        ("album/deep/two", "old two"),
        ("album/deep/kept", "kept"),
        ("album/shape/inner", "a folder before"),
    ] {
        put(into.join(path), words);
    }
    let before = into.join("album");
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&before, fs::Permissions::from_mode(0o750)).unwrap();
    let mut desk = Desk::new();
    let copied = desk.copy(
        &from.join("album"),
        &into,
        [
            ALL(Choice::Merge),
            ALL(Choice::Replace),
            ONE(Choice::KeepBoth),
        ],
    );
    assert_eq!(copied.unwrap(), Some(before.clone()));
    assert_eq!(desk.asked.len(), 3, "{:?}", desk.asked);
    assert!(desk.asked[0].can_merge);
    assert_eq!(read(before.join("one")), "new one");
    assert_eq!(read(before.join("deep/two")), "new two");
    assert_eq!(read(before.join("deep/three")), "new three");
    assert_eq!(read(before.join("deep/kept")), "kept");
    assert_eq!(read(before.join("fresh/leaf")), "new leaf");
    assert_eq!(read(before.join("shape/inner")), "a folder before");
    assert_eq!(read(before.join("shape (copy)")), "a file now");
    assert_eq!(
        fs::metadata(&before).unwrap().permissions().mode() & 0o777,
        0o750,
        "a folder merged into keeps its own permissions"
    );
    // Everything the copy made goes to Trash, and what stood there comes back.
    assert_eq!(desk.undo(), 5);
    assert_eq!(names(&before), ["deep", "one", "shape"]);
    assert_eq!(names(&before.join("deep")), ["kept", "two"]);
    assert_eq!(read(before.join("one")), "old one");
    assert_eq!(read(before.join("deep/two")), "old two");
    assert_eq!(read(from.join("album/one")), "new one");

    // A whole folder replaced by a read-only one takes its place and comes back as well.
    let locked = from.join("album");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
    let landed = desk
        .copy(&locked, &into, [ONE(Choice::Replace)])
        .unwrap()
        .unwrap();
    assert_eq!(
        fs::metadata(&landed).unwrap().permissions().mode() & 0o777,
        0o555
    );
    assert_eq!(names(&landed), ["deep", "fresh", "one", "shape"]);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&landed, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn a_failed_or_stopped_replacement_leaves_the_old_item_where_it_was() {
    let Some(environment) = isolated_test("conflict-copy-stop") else {
        return;
    };
    let (from, into) = (environment.home.join("from"), environment.home.join("into"));
    put(from.join("big"), &"x".repeat(300_000));
    put(into.join("big"), "old");
    let mut desk = Desk::new();
    let stopped = desk.run(
        Operation::Copy,
        [ONE(Choice::Replace)],
        |resolver, journal| {
            files::copy_resolved(
                &from.join("big"),
                &into,
                &mut |step| step.written() == 0,
                &mut CopyPlans::default(),
                resolver,
                journal,
            )
        },
    );
    assert!(stopped.unwrap_err().text.contains("Copy cancelled"));
    assert_eq!(read(into.join("big")), "old");
    assert_eq!(names(&into), ["big"], "the half copy is gone");
    assert!(trashed().is_empty() && !desk.history.available());

    // What was asked about is what is put aside: something else there by now is asked about anew.
    let answers = [ONE(Choice::Replace), ONE(Choice::Skip)];
    let swapped = into.join("big");
    let mut swap = true;
    let left = desk.run(Operation::Copy, answers, |resolver, journal| {
        files::copy_resolved(
            &from.join("big"),
            &into,
            &mut |step| {
                if step.written() > 0 && std::mem::take(&mut swap) {
                    fs::rename(&swapped, into.join("aside")).unwrap();
                    put(&swapped, "newcomer");
                }
                true
            },
            &mut CopyPlans::default(),
            resolver,
            journal,
        )
    });
    assert!(left.unwrap().is_none());
    assert_eq!(read(into.join("big")), "newcomer");
    assert!(trashed().is_empty());
}

#[test]
fn a_move_numbers_replaces_and_undo_reverses_both_halves() {
    let Some(environment) = isolated_test("conflict-move") else {
        return;
    };
    let (from, into) = (environment.home.join("from"), environment.home.join("into"));
    put(from.join("report.tar.gz"), "new");
    put(into.join("report.tar.gz"), "old");
    let source = from.join("report.tar.gz");
    let mut desk = Desk::new();

    assert_eq!(
        desk.shift(&source, &into, [ONE(Choice::Skip)]).unwrap(),
        Moved::Skipped
    );
    assert!(source.exists());
    let numbered = desk.shift(&source, &into, [ONE(Choice::KeepBoth)]).unwrap();
    assert_eq!(numbered, Moved::To(into.join("report (2).tar.gz")));
    assert_eq!(desk.undo(), 1);
    assert_eq!(read(&source), "new");

    let moved = desk.shift(&source, &into, [ONE(Choice::Replace)]).unwrap();
    assert_eq!(moved, Moved::To(into.join("report.tar.gz")));
    assert_eq!(
        (read(into.join("report.tar.gz")).as_str(), source.exists()),
        ("new", false)
    );
    assert_eq!(trashed(), ["report.tar.gz"]);
    assert_eq!(desk.undo(), 1);
    assert_eq!(
        (
            read(&source).as_str(),
            read(into.join("report.tar.gz")).as_str()
        ),
        ("new", "old")
    );
    assert!(trashed().is_empty());

    // A folder's number stands last, and a folder is replaced whole.
    put(from.join("v1.2/a"), "new");
    put(into.join("v1.2/b"), "old");
    let folder = from.join("v1.2");
    let numbered = desk.shift(&folder, &into, [ONE(Choice::KeepBoth)]).unwrap();
    assert_eq!(numbered, Moved::To(into.join("v1.2 (2)")));
    desk.undo();
    desk.shift(&folder, &into, [ONE(Choice::Replace)]).unwrap();
    assert_eq!(names(&into.join("v1.2")), ["a"]);
    desk.undo();
    assert_eq!(names(&into.join("v1.2")), ["b"]);
    assert_eq!(names(&folder), ["a"]);

    // Moving into the folder it is in, by any way there, does nothing and asks nothing.
    let alias = environment.home.join("alias");
    std::os::unix::fs::symlink(&from, &alias).unwrap();
    assert_eq!(
        desk.shift(&source, &alias, []).unwrap(),
        Moved::To(source.clone())
    );

    // What holds the item cannot make room for it.
    put(into.join("nest/nest/leaf"), "inside");
    let inner = into.join("nest/nest");
    desk.shift(&inner, &into, [ONE(Choice::Skip)]).unwrap();
    assert_eq!(desk.asked[0].replacement, Replacement::HoldsSource);
}

#[test]
fn a_moved_folder_merges_and_undo_empties_it_again() {
    let Some(environment) = isolated_test("conflict-move-merge") else {
        return;
    };
    let (from, into) = (environment.home.join("from"), environment.home.join("into"));
    for (path, words) in [
        ("album/one", "new one"),
        ("album/deep/two", "new two"),
        ("album/fresh/leaf", "new leaf"),
    ] {
        put(from.join(path), words);
    }
    put(into.join("album/one"), "old one");
    put(into.join("album/deep/kept"), "kept");
    let mut desk = Desk::new();
    let moved = desk
        .shift(
            &from.join("album"),
            &into,
            [ALL(Choice::Merge), ONE(Choice::Replace)],
        )
        .unwrap();
    assert_eq!(
        moved,
        Moved::Merged {
            into: into.join("album"),
            left: false
        }
    );
    assert!(names(&from).is_empty(), "the emptied folder is gone");
    assert_eq!(names(&into.join("album/deep")), ["kept", "two"]);
    assert_eq!(read(into.join("album/one")), "new one");
    assert_eq!(desk.undo(), 3);
    assert_eq!(names(&from.join("album")), ["deep", "fresh", "one"]);
    assert_eq!(read(from.join("album/deep/two")), "new two");
    assert_eq!(names(&into.join("album")), ["deep", "one"]);
    assert_eq!(read(into.join("album/one")), "old one");
    assert!(trashed().is_empty());

    // What is left out keeps its folder.
    let moved = desk
        .shift(
            &from.join("album"),
            &into,
            [ALL(Choice::Merge), ONE(Choice::Skip)],
        )
        .unwrap();
    assert!(matches!(moved, Moved::Merged { left: true, .. }));
    assert_eq!(names(&from.join("album")), ["one"]);
    assert_eq!(read(into.join("album/one")), "old one");
}

#[test]
fn storage_without_trash_never_offers_to_replace() {
    let Some(environment) = isolated_test("conflict-no-trash") else {
        return;
    };
    let (from, into) = (environment.home.join("from"), environment.home.join("into"));
    put(from.join("a"), "new");
    put(into.join("a"), "old");
    // A Trash that is a link is refused by every trashing, so nothing here can be put aside.
    let data = crate::homes::Home::Data.of_session().unwrap();
    fs::create_dir_all(&data).unwrap();
    std::os::unix::fs::symlink(environment.home.join("from"), data.join("Trash")).unwrap();
    let mut desk = Desk::new();
    desk.copy(&from.join("a"), &into, [ONE(Choice::Replace)])
        .unwrap();
    assert_eq!(desk.asked[0].replacement, Replacement::NoTrash);
    assert!(!desk.asked[0].trash_available_for_replace());
    assert_eq!(read(into.join("a")), "old");
    assert_eq!(names(&into), ["a"]);
}

#[test]
fn an_extraction_asks_once_it_is_finished_and_merges_into_a_folder_there() {
    use crate::archive::{extract_resolved, Extraction};
    let Some(environment) = isolated_test("conflict-extract") else {
        return;
    };
    let home = &environment.home;
    put(home.join("pack/a"), "new a");
    put(home.join("pack/b"), "new b");
    let archive = home.join("pack.zip");
    crate::archive::create(&[home.join("pack")], &archive, &mut crate::ignore_progress).unwrap();
    fs::remove_dir_all(home.join("pack")).unwrap();
    put(home.join("pack/a"), "old a");
    let mut desk = Desk::new();
    let extract = |desk: &mut Desk, answers: Vec<Option<Answer>>| {
        desk.run(Operation::Extract, answers, |resolver, journal| {
            extract_resolved(
                &archive,
                &home.join("pack"),
                None,
                &mut crate::ignore_progress,
                &AtomicBool::new(false),
                resolver,
                journal,
            )
        })
    };
    assert_eq!(
        extract(&mut desk, vec![ONE(Choice::Skip)]).unwrap(),
        Extraction::Skipped
    );
    assert_eq!(desk.asked[0].source.path, archive);
    assert!(desk.asked[0].can_merge);
    assert_eq!(names(&home.join("pack")), ["a"]);

    assert_eq!(
        extract(&mut desk, vec![ONE(Choice::KeepBoth)]).unwrap(),
        Extraction::Done(home.join("pack (2)"))
    );
    assert_eq!(names(&home.join("pack (2)")), ["a", "b"]);

    assert_eq!(
        extract(&mut desk, vec![ONE(Choice::Merge), ONE(Choice::Replace)]).unwrap(),
        Extraction::Done(home.join("pack"))
    );
    assert_eq!(read(home.join("pack/a")), "new a");
    assert_eq!(read(home.join("pack/b")), "new b");
    assert_eq!(desk.undo(), 2);
    assert_eq!(names(&home.join("pack")), ["a"]);
    assert_eq!(read(home.join("pack/a")), "old a");
    assert!(extract(&mut desk, vec![None]).is_err());
    assert!(names(home)
        .iter()
        .all(|name| !name.starts_with(".seeddesk")));
}
