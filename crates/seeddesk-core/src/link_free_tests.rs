use super::*;
use std::{
    fs,
    os::{
        fd::AsFd,
        unix::fs::{symlink, MetadataExt},
    },
};

fn account_folder() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let real = fs::canonicalize(temp.path()).unwrap();
    let chosen = real.join("chosen.txt");
    let other = real.join("other.txt");
    seeddesk_atomic_file::write(&chosen, b"chosen").unwrap();
    seeddesk_atomic_file::write(&other, b"other").unwrap();
    (temp, chosen, other)
}

fn access_mode(descriptor: &OwnedFd) -> rustix::fs::OFlags {
    rustix::fs::fcntl_getfl(descriptor).unwrap() & rustix::fs::OFlags::RWMODE
}

#[test]
fn a_link_free_open_refuses_every_link_in_the_path() {
    seeddesk_test_seal::seal_test!();
    let (temp, chosen, _) = account_folder();
    let folder = chosen.parent().unwrap().to_path_buf();
    fs::create_dir(folder.join("real")).unwrap();
    seeddesk_atomic_file::write(folder.join("real/inside.txt"), b"inside").unwrap();
    symlink(&chosen, folder.join("last-link")).unwrap();
    symlink("real", folder.join("middle-link")).unwrap();

    let opened = open_link_free(&chosen, ObjectKind::File, false).unwrap();
    assert_eq!(access_mode(&opened), rustix::fs::OFlags::RDONLY);
    let editable = open_link_free(&chosen, ObjectKind::File, true).unwrap();
    assert_eq!(access_mode(&editable), rustix::fs::OFlags::RDWR);
    assert!(open_link_free(&folder, ObjectKind::Folder, false).is_ok());
    assert!(open_link_free(&folder, ObjectKind::Either, false).is_ok());
    assert!(open_link_free(&chosen, ObjectKind::Either, false).is_ok());

    for (refused, kind) in [
        (folder.join("last-link"), ObjectKind::File),
        (folder.join("middle-link/inside.txt"), ObjectKind::File),
        (folder.join("middle-link"), ObjectKind::Folder),
        (chosen.clone(), ObjectKind::Folder),
        (folder.clone(), ObjectKind::File),
        (folder.join("missing"), ObjectKind::Either),
    ] {
        assert!(
            open_link_free(&refused, kind, false).is_err(),
            "{} as {kind:?}",
            refused.display()
        );
    }
    drop(temp);
}

#[test]
fn a_link_free_open_refuses_a_magic_link_and_a_fifo() {
    seeddesk_test_seal::seal_test!();
    let (temp, chosen, _) = account_folder();
    let held = fs::File::open(&chosen).unwrap();
    // descriptor-path: in-process the test opens its own descriptor's name, which no child sees
    let magic = PathBuf::from(format!("/proc/self/fd/{}", held.as_raw_fd()));
    assert!(open_link_free(&magic, ObjectKind::File, false).is_err());

    let fifo = chosen.parent().unwrap().join("fifo");
    let name = CString::new(fifo.as_os_str().as_bytes()).unwrap();
    // SAFETY: `name` is a complete pathname inside this test's folder.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    assert!(open_link_free(&fifo, ObjectKind::Either, false).is_err());
    drop(temp);
}

#[test]
fn a_regular_file_with_a_second_hard_link_opens() {
    seeddesk_test_seal::seal_test!();
    let (temp, chosen, _) = account_folder();
    let second = chosen.parent().unwrap().join("second-name.txt");
    fs::hard_link(&chosen, &second).unwrap();
    let opened = open_link_free(&second, ObjectKind::File, false).unwrap();
    let stat = rustix::fs::fstat(&opened).unwrap();
    assert_eq!(stat.st_ino, fs::metadata(&chosen).unwrap().ino());
    drop(temp);
}

#[test]
fn an_open_beneath_a_folder_follows_only_links_that_stay_inside() {
    seeddesk_test_seal::seal_test!();
    let (temp, chosen, other) = account_folder();
    let folder = chosen.parent().unwrap().to_path_buf();
    let shared = folder.join("shared");
    fs::create_dir_all(shared.join("inner")).unwrap();
    seeddesk_atomic_file::write(shared.join("inner/kept.txt"), b"kept").unwrap();
    symlink("inner/kept.txt", shared.join("near")).unwrap();
    symlink("inner", shared.join("near-folder")).unwrap();
    symlink("../other.txt", shared.join("climbing")).unwrap();
    symlink(&other, shared.join("absolute")).unwrap();
    let base = open_link_free(&shared, ObjectKind::Folder, false).unwrap();

    assert!(open_beneath(
        base.as_fd(),
        Path::new("inner/kept.txt"),
        ObjectKind::File,
        false
    )
    .is_ok());
    assert!(open_beneath(base.as_fd(), Path::new("near"), ObjectKind::File, false).is_ok());
    assert!(open_beneath(
        base.as_fd(),
        Path::new("near-folder/kept.txt"),
        ObjectKind::File,
        false
    )
    .is_ok());
    for refused in ["climbing", "absolute", "../other.txt", "/etc/hostname"] {
        assert!(
            open_beneath(base.as_fd(), Path::new(refused), ObjectKind::Either, false).is_err(),
            "{refused}"
        );
    }
    drop(temp);
}

#[test]
fn an_entry_is_inspected_without_following_its_link() {
    seeddesk_test_seal::seal_test!();
    let (temp, chosen, _) = account_folder();
    let folder = chosen.parent().unwrap().to_path_buf();
    symlink(&chosen, folder.join("link")).unwrap();
    let opened = open_link_free(&folder, ObjectKind::Folder, false).unwrap();
    let link = stat_entry(opened.as_fd(), OsStr::new("link")).unwrap();
    assert_eq!(
        rustix::fs::FileType::from_raw_mode(link.st_mode),
        rustix::fs::FileType::Symlink
    );
    assert!(stat_entry(opened.as_fd(), OsStr::new("missing")).is_err());
    drop(temp);
}

#[test]
fn a_plain_file_and_folder_walk_to_themselves() {
    seeddesk_test_seal::seal_test!();
    let (temp, chosen, _) = account_folder();
    let folder = chosen.parent().unwrap().to_path_buf();
    let file = walk_links(&chosen).unwrap();
    assert_eq!(file.walked, chosen);
    assert_eq!(file.unplaced, None);
    let metadata = fs::metadata(&chosen).unwrap();
    assert_eq!((file.device, file.inode), (metadata.dev(), metadata.ino()));
    let directory = walk_links(&folder).unwrap();
    assert_eq!(directory.walked, folder);
    assert!(directory.refused_link().is_none());
    drop(temp);
}

#[test]
fn a_link_in_an_account_folder_is_reported_with_where_it_leads() {
    seeddesk_test_seal::seal_test!();
    let (temp, chosen, other) = account_folder();
    let folder = chosen.parent().unwrap();
    let link = folder.join("link.txt");
    symlink(&other, &link).unwrap();
    let walked = walk_links(&link).unwrap();
    assert_eq!(
        walked.refused_link(),
        Some(RefusedLink {
            link: link.clone(),
            target: other.clone(),
        })
    );

    let real_folder = folder.join("real");
    fs::create_dir(&real_folder).unwrap();
    seeddesk_atomic_file::write(real_folder.join("inside.txt"), b"inside").unwrap();
    let folder_link = folder.join("folder-link");
    symlink("real", &folder_link).unwrap();
    let walked = walk_links(&folder_link.join("inside.txt")).unwrap();
    assert_eq!(
        walked.refused_link(),
        Some(RefusedLink {
            link: folder_link,
            target: real_folder.join("inside.txt"),
        })
    );
    drop(temp);
}

#[test]
fn a_link_root_placed_on_the_system_disk_is_followed() {
    seeddesk_test_seal::seal_test!();
    // The sealed test sees root's files through a user namespace that maps
    // only this account, so they show the kernel's overflow owner; read that
    // owner back as root, as the broker outside any namespace sees it.
    let overflow: u32 = fs::read_to_string("/proc/sys/kernel/overflowuid")
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let as_root = |owner: u32| if owner == overflow { 0 } else { owner };
    assert!(
        fs::symlink_metadata("/bin")
            .unwrap()
            .file_type()
            .is_symlink()
            && as_root(fs::metadata("/").unwrap().uid()) == 0,
        "every supported distribution links /bin to usr/bin in a root-owned /"
    );
    let env = walk_links_trusting(Path::new("/bin/env"), |holder, root| {
        root_placed(as_root(holder.st_uid), holder.st_mode, holder.st_dev, root)
    })
    .unwrap();
    assert_eq!(env.walked, Path::new("/usr/bin/env"));
    assert_eq!(env.unplaced, None);
}

#[test]
fn a_link_in_a_trusted_folder_is_followed_without_asking() {
    seeddesk_test_seal::seal_test!();
    let (temp, chosen, _) = account_folder();
    let folder = chosen.parent().unwrap().to_path_buf();
    fs::create_dir_all(folder.join("usr/bin")).unwrap();
    seeddesk_atomic_file::write(folder.join("usr/bin/env"), b"env").unwrap();
    symlink("usr/bin", folder.join("bin")).unwrap();
    let trusted = fs::metadata(&folder).unwrap();
    let walked = walk_links_trusting(&folder.join("bin/env"), |holder, _| {
        (holder.st_dev, holder.st_ino) == (trusted.dev(), trusted.ino())
    })
    .unwrap();
    assert_eq!(walked.walked, folder.join("usr/bin/env"));
    assert_eq!(walked.unplaced, None);
    drop(temp);
}

#[test]
fn only_a_folder_root_alone_could_write_on_the_system_disk_holds_followed_links() {
    seeddesk_test_seal::seal_test!();
    assert!(root_placed(0, 0o040_755, 7, 7));
    assert!(!root_placed(0, 0o040_755, 8, 7), "another filesystem");
    assert!(!root_placed(0, 0o040_775, 7, 7), "writable by its group");
    assert!(!root_placed(0, 0o041_777, 7, 7), "writable by everyone");
    assert!(!root_placed(1000, 0o040_755, 7, 7), "an account's folder");
}

#[test]
fn parent_traversal_and_relative_paths_are_refused() {
    seeddesk_test_seal::seal_test!();
    for refused in ["relative/path", "/tmp/../etc/passwd"] {
        assert!(walk_links(Path::new(refused)).is_err(), "{refused}");
    }
}

#[test]
fn a_link_cycle_ends_the_walk() {
    seeddesk_test_seal::seal_test!();
    let (temp, chosen, _) = account_folder();
    let folder = chosen.parent().unwrap().to_path_buf();
    symlink("b", folder.join("a")).unwrap();
    symlink("a", folder.join("b")).unwrap();
    let error = walk_links(&folder.join("a")).expect_err("a cycle of links");
    assert!(format!("{error:#}").contains("too many links"), "{error:#}");
    drop(temp);
}

fn identity_of(path: &Path) -> (u64, u64) {
    let metadata = fs::metadata(path).unwrap();
    (metadata.dev(), metadata.ino())
}

fn ancestors_from_root(path: &Path) -> Vec<(u64, u64)> {
    let mut chain = path
        .ancestors()
        .skip(1)
        .map(identity_of)
        .collect::<Vec<_>>();
    chain.reverse();
    chain
}

#[test]
fn walk_above_lists_real_ancestors_even_through_parent_links() {
    seeddesk_test_seal::seal_test!();
    let (temp, chosen, _) = account_folder();
    let folder = chosen.parent().unwrap().to_path_buf();
    let target_dir = folder.join("real/nested");
    let link_holder = folder.join("holder/deep");
    fs::create_dir_all(&target_dir).unwrap();
    fs::create_dir_all(&link_holder).unwrap();
    let target_file = target_dir.join("note.txt");
    seeddesk_atomic_file::write(&target_file, b"note").unwrap();
    symlink("../../real/nested", link_holder.join("jump")).unwrap();

    let walked_file = walk_links(&target_file).unwrap();
    assert_eq!(walked_file.above, ancestors_from_root(&target_file));
    assert!(walked_file.is_file());
    assert!(!walked_file.is_dir());

    let walked_dir = walk_links(&target_dir).unwrap();
    assert_eq!(walked_dir.above, ancestors_from_root(&target_dir));
    assert!(walked_dir.is_dir());
    assert!(!walked_dir.is_file());

    let mut passed = BTreeSet::new();
    let through_link =
        walk_links_recording(&link_holder.join("jump/note.txt"), |_, _| true, &mut passed).unwrap();
    assert_eq!(through_link.walked, target_file);
    assert_eq!(through_link.above, ancestors_from_root(&target_file));
    assert!(passed.contains(&identity_of(&link_holder)));
    assert!(passed.contains(&identity_of(&folder.join("holder"))));
    assert!(passed.contains(&identity_of(&target_dir)));
    drop(temp);
}

#[test]
fn recording_walk_keeps_passed_folders_when_target_or_link_destination_is_missing() {
    seeddesk_test_seal::seal_test!();
    let (temp, chosen, _) = account_folder();
    let folder = chosen.parent().unwrap().to_path_buf();
    let existing = folder.join("existing");
    fs::create_dir(&existing).unwrap();

    let mut passed = BTreeSet::new();
    assert!(walk_links_recording(
        &existing.join("missing-parent/missing-child"),
        |_, _| true,
        &mut passed,
    )
    .is_err());
    let mut expected: BTreeSet<_> = ancestors_from_root(&existing).into_iter().collect();
    expected.insert(identity_of(&existing));
    assert_eq!(passed, expected);

    let holder = folder.join("links");
    let dest_parent = folder.join("elsewhere");
    fs::create_dir(&holder).unwrap();
    fs::create_dir(&dest_parent).unwrap();
    symlink(dest_parent.join("gone"), holder.join("dangling")).unwrap();

    let mut passed = BTreeSet::new();
    assert!(walk_links_recording(&holder.join("dangling"), |_, _| true, &mut passed).is_err());
    assert!(passed.contains(&identity_of(&holder)));
    assert!(passed.contains(&identity_of(&dest_parent)));
    drop(temp);
}
