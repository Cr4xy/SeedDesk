use super::*;
use crate::test_support::Directory;
use std::cell::{Cell, RefCell};
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::symlink;

fn inspect(paths: Vec<PathBuf>, until: usize) -> Vec<Found> {
    let (interest, inspection) = Inspect::new(7, paths.into(), true);
    let interest = Cell::new(Some(interest));
    let found = RefCell::new(Vec::new());
    inspection.run(&|answer| {
        found.borrow_mut().push(answer);
        if found.borrow().len() == until {
            drop(interest.take());
        }
        true
    });
    found.into_inner()
}

fn last_total(found: &[Found]) -> Total {
    match found.last() {
        Some(Found::Counted {
            inspection: 7,
            total,
        }) => *total,
        other => panic!("no total: {other:?}"),
    }
}

#[test]
fn properties_keep_byte_names_links_and_failures_without_reading_contents() {
    let scratch = Directory::new("properties-bytes");
    let name = OsString::from_vec(b"name-\xff".to_vec());
    let path = scratch.path.join(&name);
    seeddesk_atomic_file::write(&path, b"hello").unwrap();
    let data = read(&path);
    assert_eq!(data.name, name);
    assert_eq!(data.metadata.unwrap().bytes, 5);
    assert!(data.link.is_none());

    std::fs::create_dir(scratch.path.join("links")).unwrap();
    let link = scratch.path.join("links/link");
    symlink(Path::new("../links/..").join(&name), &link).unwrap();
    let data = read(&link);
    assert_eq!(data.metadata.unwrap().kind, Kind::Symlink);
    let held = data.link.unwrap();
    assert_eq!(held.target.unwrap(), Path::new("../links/..").join(&name));
    let real = fs::canonicalize(&scratch.path).unwrap().join(&name);
    assert_eq!(held.place, Some(real.clone()));
    assert_eq!(held.metadata.unwrap().bytes, 5);

    fs::remove_file(path).unwrap();
    let dangling = read(&link).link.unwrap();
    assert!(dangling.metadata.is_err());
    assert_eq!(dangling.place, Some(real), "where it would have to be");
    let missing = read(&scratch.path.join("missing"));
    assert!(missing.metadata.is_err() && missing.owner.is_none());
}

#[test]
fn account_names_come_from_the_lists_and_a_number_without_one_stays_a_number() {
    let list = "root:x:0:0:root:/root:/bin/sh\nbroken\n:x:7:\nfriend:x:1000:1000::/home/friend:\n";
    assert_eq!(listed_name(list, 0).as_deref(), Some("root"));
    assert_eq!(listed_name(list, 1000).as_deref(), Some("friend"));
    assert_eq!(listed_name(list, 7), None);
    assert_eq!(listed_name(list, 100), None);
    assert_eq!(account_name("/nowhere/passwd", 0), None);
}

#[test]
fn one_folder_answers_at_once_and_then_says_what_it_holds() {
    let scratch = Directory::new("properties-folder");
    fs::create_dir_all(scratch.join("folder/inner")).unwrap();
    scratch.write("folder/a", b"12345");
    scratch.write("folder/inner/b", b"123");
    let found = inspect(vec![scratch.join("folder")], usize::MAX);
    assert!(matches!(
        &found[0],
        Found::Read { inspection: 7, subject: Subject::One(one) }
            if one.metadata.as_ref().unwrap().kind == Kind::Directory
    ));
    let total = last_total(&found);
    assert_eq!((total.bytes, total.items), (8, 3));
    assert!(total.done && total.complete && !total.remembered);

    let file = inspect(vec![scratch.join("folder/a")], usize::MAX);
    assert_eq!(file.len(), 1, "a file has nothing more to count");
}

#[test]
fn several_entries_are_counted_together_and_an_unreadable_one_makes_a_floor() {
    let scratch = Directory::new("properties-several");
    fs::create_dir(scratch.join("folder")).unwrap();
    scratch.write("folder/inside", b"1234");
    scratch.write("file", b"12");
    symlink("file", scratch.join("link")).unwrap();
    let paths = ["folder", "file", "link", "gone"].map(|name| scratch.join(name));
    let found = inspect(paths.to_vec(), usize::MAX);
    let Found::Read {
        subject: Subject::Several(several),
        ..
    } = &found[0]
    else {
        panic!("several entries: {found:?}")
    };
    assert_eq!(
        (
            several.files,
            several.folders,
            several.others,
            several.unreadable
        ),
        (1, 1, 1, 1)
    );
    assert_eq!(several.parent.as_deref(), Some(scratch.path.as_path()));
    let total = last_total(&found);
    // The folder's file, the file and the four bytes the link stores.
    assert_eq!((total.bytes, total.items), (10, 4));
    assert!(total.done && !total.complete);

    let apart = inspect(
        vec![scratch.join("folder/inside"), scratch.join("file")],
        usize::MAX,
    );
    assert!(matches!(
        &apart[0],
        Found::Read { subject: Subject::Several(several), .. } if several.parent.is_none()
    ));
}

#[test]
fn a_closed_dialog_ends_the_count_and_an_unstarted_one_says_why() {
    let scratch = Directory::new("properties-closed");
    fs::create_dir(scratch.join("folder")).unwrap();
    scratch.write("folder/a", b"a");
    assert_eq!(inspect(vec![scratch.join("folder")], 1).len(), 1);

    let (interest, inspection) = Inspect::new(9, vec![scratch.join("folder")].into(), true);
    assert!(matches!(
        inspection.unstarted("no room"),
        Found::Read { inspection: 9, subject: Subject::One(one) }
            if one.metadata == Err("no room".to_owned())
    ));
    drop(interest);
    inspection.run(&|_| panic!("nobody asks any more"));
}

#[test]
fn remembered_totals_stand_in_until_a_count_is_past_them() {
    let known =
        |bytes, items| Some(seeddesk_app_file_listing::size_memory::Remembered { bytes, items });
    let counted = Total {
        bytes: 10,
        items: 2,
        complete: true,
        ..Total::default()
    };
    let shown = ahead(counted, &[known(100, 5), None, known(1, 1)]);
    assert_eq!((shown.bytes, shown.items), (111, 8));
    assert!(shown.remembered && !shown.done);
    assert_eq!(ahead(counted, &[None]), counted);
}

#[test]
fn another_programs_request_names_files_by_full_path() {
    let request = |lifetime, paths: &[&str]| Request {
        lifetime,
        paths: paths.iter().map(PathBuf::from).collect(),
    };
    assert!(request(1, &["/one", "/two"]).valid());
    assert!(!request(0, &["/one"]).valid());
    assert!(!request(1, &[]).valid());
    assert!(!request(1, &["one"]).valid());
}
