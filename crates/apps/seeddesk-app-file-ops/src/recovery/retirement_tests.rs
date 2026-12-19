use super::*;
use crate::trash::tests::Fixture;
use std::os::unix::fs::symlink;

fn move_record(from: &Path, to: &Path) -> Record {
    let prepared = Record::prepare(from).unwrap();
    relocate(from, to).unwrap();
    Record::finish(prepared, to.to_owned(), None).unwrap()
}

// Keep one observer descriptor alive to prevent inode reuse while counting only
// this object's descriptors. Other tests may freely open unrelated descriptors.
// This proves this process released its handles, not immediate block reclamation
// or that no forked child or other process holds the same inode.
fn handles_for(observer: &File) -> usize {
    let object = observer.metadata().unwrap();
    fs::read_dir("/proc/self/fd")
        .unwrap()
        .filter_map(|entry| fs::metadata(entry.unwrap().path()).ok())
        .filter(|metadata| metadata.dev() == object.dev() && metadata.ino() == object.ino())
        .count()
}

#[test]
fn purge_retires_all_older_moves_and_closes_only_the_deleted_roots() {
    let f = Fixture::new("retire-purged-roots");
    let a = f.root.join("a");
    let b = f.root.join("b");
    let folder = f.root.join("folder");
    fs::create_dir(&folder).unwrap();
    let c = folder.join("c");
    let other = f.root.join("other");
    let moved_other = f.root.join("other-moved");
    seeddesk_atomic_file::write(&a, b"deleted").unwrap();
    seeddesk_atomic_file::write(&other, b"kept").unwrap();

    let first = move_record(&a, &b);
    let observer = first.snapshot._held.try_clone().unwrap();
    let mut history = History::default();
    history.push(vec![first, move_record(&other, &moved_other)]);
    history.push(vec![move_record(&b, &c)]);
    let prepared = Record::prepare(&c).unwrap();
    let item = f.put(&c).unwrap();
    history.push(vec![Record::finish(
        prepared,
        item.entry.path.clone(),
        Some(item.clone()),
    )
    .unwrap()]);

    // A stale label can now name another object; retirement must use the hold.
    seeddesk_atomic_file::write(&b, b"replacement").unwrap();
    assert_eq!(handles_for(&observer), 4);
    assert_eq!(history.retire_deleted_roots(), 0);
    crate::trash::purge(&item).unwrap();
    assert_eq!(observer.metadata().unwrap().nlink(), 0);
    assert_eq!(history.retire_deleted_roots(), 3);
    assert_eq!(handles_for(&observer), 1);
    assert_eq!(history.batches.len(), 1);
    assert_eq!(history.batches[0].len(), 1);
    assert_eq!(history.batches[0][0].current, moved_other);
    assert_eq!(fs::read(&b).unwrap(), b"replacement");
    assert_eq!(history.undo(|_, _| ()).unwrap(), 1);
    assert_eq!(fs::read(&other).unwrap(), b"kept");
    assert!(!history.available());
    assert_eq!(history.retire_deleted_roots(), 0);
}

#[test]
fn partial_recursive_delete_retires_completed_roots_and_preserves_the_remainder() {
    let f = Fixture::new("retire-partial-delete");
    let tree = f.root.join("tree");
    fs::create_dir(&tree).unwrap();
    let old = f.root.join("old");
    let removed = tree.join("removed");
    let kept = tree.join("kept");
    let moved_kept = tree.join("kept-moved");
    seeddesk_atomic_file::write(&old, b"removed prefix").unwrap();
    seeddesk_atomic_file::write(&kept, b"unprocessed remainder").unwrap();
    let record = move_record(&old, &removed);
    let observer = record.snapshot._held.try_clone().unwrap();
    let mut history = History::default();
    history.push(vec![record, move_record(&kept, &moved_kept)]);

    // Control the destructive prefix directly: a later entry remains, so the
    // directory removal fails deterministically regardless of scheduling/ACLs.
    fs::remove_file(&removed).unwrap();
    assert!(fs::remove_dir(&tree).is_err());
    assert_eq!(history.retire_deleted_roots(), 1);
    assert_eq!(handles_for(&observer), 1);
    assert_eq!(history.batches[0].len(), 1);
    assert_eq!(history.batches[0][0].current, moved_kept);
    assert_eq!(history.undo(|_, _| ()).unwrap(), 1);
    assert_eq!(fs::read(&kept).unwrap(), b"unprocessed remainder");
}

#[test]
fn retirement_uses_live_links_and_preserves_surviving_hard_links() {
    let f = Fixture::new("retire-linked-root");
    let a = f.root.join("a");
    let b = f.root.join("b");
    let alias = f.root.join("alias");
    seeddesk_atomic_file::write(&a, b"linked").unwrap();
    let record = move_record(&a, &b);
    let observer = record.snapshot._held.try_clone().unwrap();
    let mut history = History::default();
    history.push(vec![record]);
    // Links changed after the snapshot; its recorded metadata is insufficient.
    fs::hard_link(&b, &alias).unwrap();
    fs::remove_file(&b).unwrap();
    assert_eq!(observer.metadata().unwrap().nlink(), 1);
    assert_eq!(history.retire_deleted_roots(), 0);
    assert!(history.available());
    assert_eq!(handles_for(&observer), 2);
    fs::remove_file(&alias).unwrap();
    assert_eq!(history.retire_deleted_roots(), 1);
    assert_eq!(handles_for(&observer), 1);
    assert!(!history.available());
}

#[test]
fn retirement_does_not_follow_symlinks_or_drop_a_linked_directory_root() {
    let f = Fixture::new("retire-links-and-directories");
    let target = f.root.join("target");
    let link = f.root.join("link");
    let moved_link = f.root.join("link-moved");
    let directory = f.root.join("directory");
    let moved_directory = f.root.join("directory-moved");
    seeddesk_atomic_file::write(&target, b"target survives").unwrap();
    symlink(&target, &link).unwrap();
    fs::create_dir(&directory).unwrap();
    seeddesk_atomic_file::write(directory.join("child"), b"child").unwrap();
    let record = move_record(&link, &moved_link);
    let observer = record.snapshot._held.try_clone().unwrap();
    let mut history = History::default();
    history.push(vec![record, move_record(&directory, &moved_directory)]);

    fs::remove_file(&moved_link).unwrap();
    fs::remove_file(moved_directory.join("child")).unwrap();
    assert_eq!(history.retire_deleted_roots(), 1);
    assert_eq!(handles_for(&observer), 1);
    assert_eq!(fs::read(&target).unwrap(), b"target survives");
    assert_eq!(history.batches[0].len(), 1);
    assert_eq!(history.batches[0][0].current, moved_directory);
    fs::remove_dir(&moved_directory).unwrap();
    assert_eq!(history.retire_deleted_roots(), 1);
    assert!(!history.available());
}
