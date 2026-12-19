//! Re-reading a clean document's own file: installed only while the document
//! is exactly as clean as when the read began, without superseding an Open
//! or touching what waits to leave.

use std::path::PathBuf;
use std::time::Instant;

use super::save_order::{Owner, Service};
use super::{Flow, Kind, Step, Unsaved};
use crate::test_support::Directory;

fn opened(directory: &Directory) -> (Flow, PathBuf) {
    let path = directory.join("picture.txt");
    seeddesk_atomic_file::write(&path, b"before").unwrap();
    let mut flow = Flow::unkept(Kind::new(
        "Paint",
        "picture",
        crate::files::Filter::named("Pictures", ["txt"]),
        "unused",
    ))
    .with_save_order(Service::from_owner(
        Owner::open(&directory.join("order")).unwrap(),
    ));
    flow.opened(&path);
    (flow, path)
}

#[test]
fn a_clean_document_takes_its_files_new_content_as_a_new_clean_revision() {
    let directory = Directory::new("refresh-clean");
    let (mut flow, path) = opened(&directory);
    let open = flow.begin_read();
    let receipt = flow.begin_refresh().expect("a clean document with a file");
    assert_eq!(receipt.path(), path);
    assert!(
        flow.read_is_current(&open),
        "an Open's read is not superseded"
    );
    let revision = flow.revision();
    assert_eq!(flow.refreshed_for(&receipt, &path), Some(Step::Nothing));
    assert_eq!(flow.revision(), revision.wrapping_add(1));
    assert!(!flow.unsaved());
    assert_eq!(flow.path(), Some(path.as_path()));
    assert!(!flow.refresh_is_current(&receipt), "installed once");
    assert_eq!(flow.close(), Step::Close);
}

#[test]
fn a_document_with_anything_to_lose_or_waiting_to_leave_is_not_refreshed() {
    for case in ["edit", "draft", "leave", "save", "other file", "replaced"] {
        let directory = Directory::new("refresh-refused");
        let (mut flow, path) = opened(&directory);
        let receipt = flow.begin_refresh().unwrap();
        let mut refused_at_start = true;
        match case {
            "edit" => flow.changed(Instant::now()),
            "draft" => flow.set_external_unsaved(true),
            "leave" => {
                flow.changed(Instant::now());
                assert_eq!(flow.close(), Step::Nothing);
                assert_eq!(flow.answer(Unsaved::Save), Step::Save(path.clone()));
            }
            "save" => {
                flow.save_in_background(path.clone(), |path| {
                    seeddesk_atomic_file::Replacing::create(path).map_err(|e| e.to_string())
                });
            }
            "other file" => {
                refused_at_start = false;
                assert_eq!(
                    flow.refreshed_for(&receipt, &directory.join("other.txt")),
                    None
                );
                assert!(flow.refresh_is_current(&receipt));
            }
            _ => {
                flow.opened(&directory.join("other.txt"));
                refused_at_start = false;
            }
        }
        if case != "other file" {
            assert!(!flow.refresh_is_current(&receipt), "{case}");
            assert_eq!(flow.refreshed_for(&receipt, &path), None, "{case}");
        }
        if refused_at_start {
            assert!(flow.begin_refresh().is_none(), "{case}");
        }
        let _ = flow.finish_saves_for_test();
    }
}
