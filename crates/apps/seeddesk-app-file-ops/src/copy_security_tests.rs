//! Deterministic copy replacements use owned fixtures and progress boundaries.
use super::*;
use crate::test_support::Directory;
use std::os::unix::{
    ffi::OsStringExt,
    fs::{symlink, PermissionsExt},
};

fn tree(scratch: &Directory) -> (PathBuf, PathBuf) {
    scratch.write("source/a", b"original a");
    scratch.write("source/b", b"original b");
    fs::create_dir(scratch.join("into")).unwrap();
    (scratch.join("source"), scratch.join("into"))
}

#[test]
fn source_directory_replacement_during_file_copy_keeps_original_children() {
    let scratch = Directory::new("copy-source-custody");
    let (source, into) = tree(&scratch);
    scratch.write("decoy/a", b"private a");
    scratch.write("decoy/b", b"private b");
    fs::set_permissions(scratch.join("decoy"), fs::Permissions::from_mode(0o700)).unwrap();
    let mut replaced = false;
    let copied = copy_observed(&source, &into, &mut |bytes| {
        if bytes > 0 && !replaced {
            fs::rename(&source, scratch.join("original")).unwrap();
            symlink(scratch.join("decoy"), &source).unwrap();
            replaced = true;
        }
        true
    })
    .unwrap();
    assert!(replaced);
    assert_eq!(fs::read(copied.join("a")).unwrap(), b"original a");
    assert_eq!(fs::read(copied.join("b")).unwrap(), b"original b");
}

#[test]
fn destination_directory_replacement_cannot_redirect_children_or_chmod() {
    let scratch = Directory::new("copy-output-custody");
    let (source, into) = tree(&scratch);
    let decoy = scratch.join("decoy");
    fs::create_dir(&decoy).unwrap();
    fs::set_permissions(&decoy, fs::Permissions::from_mode(0o710)).unwrap();
    fs::set_permissions(&source, fs::Permissions::from_mode(0o755)).unwrap();
    let moved = scratch.join("held-output");
    let mut replaced = false;
    copy_observed(&source, &into, &mut |bytes| {
        if bytes > 0 && !replaced {
            fs::rename(into.join("source"), &moved).unwrap();
            symlink(&decoy, into.join("source")).unwrap();
            replaced = true;
        }
        true
    })
    .unwrap();
    assert!(replaced);
    assert_eq!(fs::read(moved.join("a")).unwrap(), b"original a");
    assert_eq!(fs::read(moved.join("b")).unwrap(), b"original b");
    assert_eq!(fs::read_dir(&decoy).unwrap().count(), 0);
    assert_eq!(fs::metadata(&decoy).unwrap().mode() & 0o777, 0o710);
    assert_eq!(fs::metadata(&moved).unwrap().mode() & 0o777, 0o755);
}

#[test]
fn selected_regular_file_and_parent_aliases_survive_replacement_before_first_read() {
    let scratch = Directory::new("copy-selected-custody");
    scratch.write("actual/source", b"selected inode");
    scratch.write("decoy/source", b"unselected inode");
    fs::create_dir(scratch.join("into")).unwrap();
    symlink(scratch.join("actual"), scratch.join("source-alias")).unwrap();
    symlink(scratch.join("into"), scratch.join("into-alias")).unwrap();
    let mut replaced = false;
    copy_observed(
        &scratch.join("source-alias/source"),
        &scratch.join("into-alias"),
        &mut |_| {
            if !replaced {
                fs::rename(scratch.join("actual/source"), scratch.join("original")).unwrap();
                symlink(scratch.join("decoy/source"), scratch.join("actual/source")).unwrap();
                fs::remove_file(scratch.join("source-alias")).unwrap();
                fs::remove_file(scratch.join("into-alias")).unwrap();
                symlink(scratch.join("decoy"), scratch.join("source-alias")).unwrap();
                symlink(scratch.join("decoy"), scratch.join("into-alias")).unwrap();
                replaced = true;
            }
            true
        },
    )
    .unwrap();
    assert_eq!(
        fs::read(scratch.join("into/source")).unwrap(),
        b"selected inode"
    );
    assert_eq!(
        fs::read(scratch.join("decoy/source")).unwrap(),
        b"unselected inode"
    );
    assert_eq!(fs::read_dir(scratch.join("decoy")).unwrap().count(), 1);
}

#[test]
fn selected_and_nested_links_keep_their_raw_targets_and_names() {
    let scratch = Directory::new("copy-raw-link-custody");
    let (source, into) = tree(&scratch);
    let name = std::ffi::OsString::from_vec(vec![b'l', 0xff]);
    let target = PathBuf::from(std::ffi::OsString::from_vec(vec![b'.', b'.', b'/', 0xfe]));
    for (name, target) in [
        (name, target),
        ("absolute".into(), scratch.join("absent")),
        ("relative".into(), PathBuf::from("../source/a")),
    ] {
        let path = source.join(&name);
        symlink(&target, &path).unwrap();
        let copied_link = copy(&path, &into).unwrap();
        assert_eq!(fs::read_link(copied_link).unwrap(), target);
    }
    let copied_tree = copy(&source, &into).unwrap();
    for entry in fs::read_dir(&source).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_symlink() {
            assert_eq!(
                fs::read_link(copied_tree.join(entry.file_name())).unwrap(),
                fs::read_link(entry.path()).unwrap()
            );
        }
    }
}

#[test]
fn a_pinned_selected_link_is_not_followed_or_replaced() {
    let scratch = Directory::new("copy-selected-link");
    fs::create_dir(scratch.join("into")).unwrap();
    symlink("original-target", scratch.join("link")).unwrap();
    let mut replaced = false;
    copy_observed(&scratch.join("link"), &scratch.join("into"), &mut |_| {
        if !replaced {
            fs::remove_file(scratch.join("link")).unwrap();
            symlink("other-target", scratch.join("link")).unwrap();
            replaced = true;
        }
        true
    })
    .unwrap();
    assert_eq!(
        fs::read_link(scratch.join("into/link")).unwrap(),
        PathBuf::from("original-target")
    );
}

#[test]
fn unsupported_nodes_are_refused_without_opening_contents_or_creating_output() {
    let scratch = Directory::new("copy-unsupported-nodes");
    fs::create_dir(scratch.join("into")).unwrap();
    let fifo = scratch.join("fifo");
    rustix::fs::mknodat(
        rustix::fs::CWD,
        &fifo,
        rustix::fs::FileType::Fifo,
        rustix::fs::Mode::RUSR,
        0,
    )
    .unwrap();
    let socket = scratch.join("socket");
    let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    for path in [fifo, socket] {
        assert!(copy(&path, &scratch.join("into"))
            .unwrap_err()
            .contains("Only regular files"));
    }
    assert_eq!(fs::read_dir(scratch.join("into")).unwrap().count(), 0);
}

#[test]
fn a_destination_claimed_while_the_copy_is_written_is_never_followed_or_replaced() {
    let scratch = Directory::new("copy-claimed-destination");
    scratch.write("source", b"incoming");
    scratch.write("decoy", b"kept");
    fs::create_dir(scratch.join("into")).unwrap();
    let mut claimed = false;
    let copied = copy_observed(&scratch.join("source"), &scratch.join("into"), &mut |_| {
        if !claimed {
            symlink(scratch.join("decoy"), scratch.join("into/source")).unwrap();
            claimed = true;
        }
        true
    })
    .unwrap();
    assert_eq!(copied, scratch.join("into/source (copy)"));
    assert_eq!(fs::read(copied).unwrap(), b"incoming");
    assert_eq!(fs::read(scratch.join("decoy")).unwrap(), b"kept");
    assert_eq!(
        fs::read_link(scratch.join("into/source")).unwrap(),
        scratch.join("decoy")
    );
}

fn fixture_descriptors(root: &Path) -> usize {
    fs::read_dir("/proc/self/fd")
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| fs::read_link(entry.path()).is_ok_and(|path| path.starts_with(root)))
        .count()
}

#[test]
fn copy_releases_its_own_handles_on_success_and_cancellation() {
    let scratch = Directory::new("copy-handle-lifetime");
    scratch.write("source/a/b/c/data", b"owned fixture");
    fs::create_dir(scratch.join("into")).unwrap();
    let mut peak = 0;
    let result = copy_observed(&scratch.join("source"), &scratch.join("into"), &mut |_| {
        peak = peak.max(fixture_descriptors(&scratch.path));
        true
    });
    assert!(result.is_ok());
    assert!(peak > 0);
    assert!(
        peak <= 2 * 4 + 5,
        "active depth, pinned leaf, reader and writer: {peak}"
    );
    assert_eq!(fixture_descriptors(&scratch.path), 0);
    let cancelled = copy_observed(
        &scratch.join("source"),
        &scratch.join("into"),
        &mut |bytes| bytes == 0,
    );
    assert!(cancelled.is_err());
    assert_eq!(fixture_descriptors(&scratch.path), 0);
    println!("COPY_FD_SHAPE depth=4 peak_fixture_fds={peak} retained_after=0");
}

#[test]
fn copying_into_a_write_only_directory_does_not_require_listing_it() {
    let scratch = Directory::new("copy-write-only-destination");
    let (source, into) = tree(&scratch);
    fs::set_permissions(&into, fs::Permissions::from_mode(0o300)).unwrap();
    let file = copy(&source.join("a"), &into);
    let directory = copy(&source, &into);
    fs::set_permissions(&into, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(fs::read(file.unwrap()).unwrap(), b"original a");
    assert_eq!(
        fs::read(directory.unwrap().join("b")).unwrap(),
        b"original b"
    );
}

#[test]
fn a_creation_mask_removing_owner_read_does_not_break_directory_copy() {
    let Some(_environment) = crate::test_support::isolated_test("copy-directory-creation-mask")
    else {
        return;
    };
    let scratch = Directory::new("copy-directory-creation-mask");
    let (source, into) = tree(&scratch);
    let previous = rustix::process::umask(rustix::fs::Mode::from_raw_mode(0o400));
    let copied = copy(&source, &into);
    rustix::process::umask(previous);
    let copied = copied.unwrap();
    assert_eq!(fs::read(copied.join("a")).unwrap(), b"original a");
    assert_eq!(fs::read(copied.join("b")).unwrap(), b"original b");
}

#[test]
#[ignore = "opt-in performance workload"]
fn measure_small_local_copy() {
    let scratch = Directory::new("copy-local-measurement");
    let count = 8 * seeddesk_app_ui::performance::scale();
    for index in 0..count {
        scratch.write(format!("source/branch/item-{index}"), [b'x'; 1024]);
    }
    fs::create_dir(scratch.join("into")).unwrap();
    println!(
        "COPY_FIXTURE filesystem_type={}",
        rustix::fs::statfs(&scratch.path).unwrap().f_type
    );
    // Scope includes Copy, its per-file flushes, one-byte-count verification and
    // removal of the owned completed copy. Fixture construction is untimed.
    seeddesk_app_ui::performance::measure(
        || {
            let copied = copy(&scratch.join("source"), &scratch.join("into")).unwrap();
            assert_eq!(
                fs::metadata(copied.join("branch/item-0")).unwrap().len(),
                1024
            );
            fs::remove_dir_all(copied).unwrap();
            count as u64
        },
        count,
    );
}

#[test]
fn copied_regular_files_preserve_rwx_without_setuid_or_setgid() {
    let scratch = Directory::new("copy-regular-modes");
    let source = scratch.join("source");
    let into = scratch.join("into");
    fs::create_dir(&source).unwrap();
    fs::create_dir(&into).unwrap();
    let modes = [0o4755, 0o2750, 0o6751, 0o7640, 0o0640, 0o0755];
    for mode in modes {
        let file = source.join(format!("mode-{mode:o}"));
        seeddesk_atomic_file::write(&file, b"ordinary data, never executed").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o7777,
            mode
        );
        let copied = copy(&file, &into).unwrap();
        assert_eq!(fs::read(&copied).unwrap(), b"ordinary data, never executed");
        assert_eq!(
            fs::metadata(copied).unwrap().permissions().mode() & 0o7777,
            mode & !0o6000
        );
    }
    let copied = copy(&source, &into).unwrap();
    for mode in modes {
        let name = format!("mode-{mode:o}");
        assert_eq!(
            fs::metadata(copied.join(&name))
                .unwrap()
                .permissions()
                .mode()
                & 0o7777,
            mode & !0o6000
        );
        assert_eq!(
            fs::metadata(source.join(name))
                .unwrap()
                .permissions()
                .mode()
                & 0o7777,
            mode
        );
    }
}

#[test]
fn copied_directories_keep_setgid_sticky_and_rwx_modes() {
    let scratch = Directory::new("copy-directory-modes");
    let source = scratch.join("source");
    let into = scratch.join("into");
    fs::create_dir(&source).unwrap();
    fs::create_dir(&into).unwrap();
    let child = source.join("child");
    fs::create_dir(&child).unwrap();
    seeddesk_atomic_file::write(child.join("data"), b"kept").unwrap();
    fs::set_permissions(&source, fs::Permissions::from_mode(0o3770)).unwrap();
    fs::set_permissions(&child, fs::Permissions::from_mode(0o2775)).unwrap();
    fs::set_permissions(&into, fs::Permissions::from_mode(0o2770)).unwrap();
    let copied = copy(&source, &into).unwrap();
    assert_eq!(
        fs::metadata(&copied).unwrap().permissions().mode() & 0o7777,
        0o3770
    );
    assert_eq!(
        fs::metadata(copied.join("child"))
            .unwrap()
            .permissions()
            .mode()
            & 0o7777,
        0o2775
    );
    assert_eq!(
        fs::metadata(&into).unwrap().permissions().mode() & 0o7777,
        0o2770
    );
    assert_eq!(fs::read(copied.join("child/data")).unwrap(), b"kept");
}
