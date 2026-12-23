use super::*;
use std::fs;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::{symlink, MetadataExt};

#[test]
fn raw_names_and_links_are_removed_through_an_ordinary_symlinked_parent() {
    seeddesk_test_seal::seal_test!();
    let fixture = tempfile::tempdir().unwrap();
    let keep = fixture.path().join("keep");
    fs::create_dir(&keep).unwrap();
    seeddesk_atomic_file::write(keep.join("sentinel"), b"private").unwrap();
    let parent = fixture.path().join("parent");
    let alias = fixture.path().join("alias");
    fs::create_dir(&parent).unwrap();
    symlink(&parent, &alias).unwrap();
    let raw = std::ffi::OsString::from_vec(b"tree-\xff".to_vec());
    let tree = parent.join(&raw);
    fs::create_dir(&tree).unwrap();
    fs::create_dir(tree.join("inner")).unwrap();
    seeddesk_atomic_file::write(tree.join("inner/data"), b"ordinary").unwrap();
    symlink(&keep, tree.join("link")).unwrap();
    symlink("absent", tree.join("dangling")).unwrap();
    remove(&alias.join(&raw)).unwrap();
    assert!(!tree.exists());
    assert_eq!(fs::read(keep.join("sentinel")).unwrap(), b"private");
    symlink(&keep, parent.join("selected-link")).unwrap();
    remove(&alias.join("selected-link")).unwrap();
    assert!(fs::symlink_metadata(parent.join("selected-link")).is_err());
    assert_eq!(fs::read(keep.join("sentinel")).unwrap(), b"private");
    seeddesk_atomic_file::write(parent.join("file"), b"file").unwrap();
    remove(&alias.join("file")).unwrap();
    assert!(!parent.join("file").exists());
    assert!(remove(Path::new("/")).is_err());
    assert!(remove(&parent.join("missing")).is_err());
}

#[test]
fn a_directory_replaced_by_a_link_is_unlinked_without_entering_its_target() {
    seeddesk_test_seal::seal_test!();
    let fixture = tempfile::tempdir().unwrap();
    let tree = fixture.path().join("tree");
    let child = tree.join("child");
    let moved = fixture.path().join("moved");
    let keep = fixture.path().join("keep");
    fs::create_dir_all(&child).unwrap();
    fs::create_dir(&keep).unwrap();
    seeddesk_atomic_file::write(child.join("original"), b"original").unwrap();
    seeddesk_atomic_file::write(keep.join("sentinel"), b"private").unwrap();
    let mut replaced = false;
    remove_with(&tree, &mut |parent, name| {
        if name.to_bytes() == b"child" {
            assert!(!replaced);
            replaced = true;
            fs::rename(&child, &moved).unwrap();
            symlink(&keep, &child).unwrap();
        }
        open_directory(parent, name)
    })
    .unwrap();
    assert!(replaced);
    assert!(!tree.exists());
    assert_eq!(fs::read(keep.join("sentinel")).unwrap(), b"private");
    assert_eq!(fs::read(moved.join("original")).unwrap(), b"original");
}

#[test]
fn ancestor_replacement_after_open_does_not_redirect_the_active_walk() {
    seeddesk_test_seal::seal_test!();
    let fixture = tempfile::tempdir().unwrap();
    let parent = fixture.path().join("parent");
    let moved = fixture.path().join("moved");
    let private = fixture.path().join("private");
    fs::create_dir_all(parent.join("tree/inner")).unwrap();
    seeddesk_atomic_file::write(parent.join("tree/inner/file"), b"selected").unwrap();
    fs::create_dir_all(private.join("tree")).unwrap();
    seeddesk_atomic_file::write(private.join("tree/sentinel"), b"private").unwrap();
    remove_with(&parent.join("tree"), &mut |fd, name| {
        let opened = open_directory(fd, name)?;
        if name.to_bytes() == b"tree" {
            fs::rename(&parent, &moved).unwrap();
            symlink(&private, &parent).unwrap();
        }
        Ok(opened)
    })
    .unwrap();
    assert!(!moved.join("tree").exists());
    assert_eq!(fs::read(private.join("tree/sentinel")).unwrap(), b"private");
}

#[test]
fn the_first_refused_directory_preserves_itself_and_every_later_entry() {
    seeddesk_test_seal::seal_test!();
    let fixture = tempfile::tempdir().unwrap();
    let tree = fixture.path().join("tree");
    for name in ["child-a", "child-b", "child-c"] {
        fs::create_dir_all(tree.join(name)).unwrap();
        seeddesk_atomic_file::write(tree.join(name).join("sentinel"), b"kept").unwrap();
    }
    let mut visited = Vec::new();
    let error = remove_with(&tree, &mut |parent, name| {
        if name.to_bytes().starts_with(b"child-") {
            visited.push(OsStr::from_bytes(name.to_bytes()).to_owned());
            if visited.len() == 2 {
                return Err(Errno::XDEV);
            }
        }
        open_directory(parent, name)
    })
    .unwrap_err();
    assert_eq!(visited.len(), 2, "stop without opening a later sibling");
    assert!(
        !tree.join(&visited[0]).exists(),
        "the completed prefix is gone"
    );
    assert!(matches!(error, Error::MountBoundary(ref path) if path == &tree.join(&visited[1])));
    for name in ["child-a", "child-b", "child-c"] {
        if OsStr::new(name) != visited[0] {
            assert_eq!(fs::read(tree.join(name).join("sentinel")).unwrap(), b"kept");
        }
    }
}

#[test]
fn kernel_mount_boundaries_preserve_tmpfs_and_same_device_bind_contents() {
    seeddesk_test_seal::seal_test!();
    const FIXTURE: &str = "SEEDDESK_REMOVE_MOUNT_FIXTURE";
    let Some(root) = std::env::var_os(FIXTURE) else {
        // Reuse the seal's supported bwrap isolation path. All additional
        // mounts cover owned fixture directories, never host data, and die
        // with this child namespace before TempDir performs its cleanup.
        let root = tempfile::tempdir().unwrap();
        for name in ["tree/volume", "tree/bound", "source"] {
            fs::create_dir_all(root.path().join(name)).unwrap();
        }
        seeddesk_atomic_file::write(root.path().join("source/sentinel"), b"bound data").unwrap();
        let name = std::thread::current().name().unwrap().to_owned();
        let output = std::process::Command::new("/usr/bin/bwrap")
            .args([
                "--unshare-user",
                "--unshare-pid",
                "--die-with-parent",
                "--bind",
                "/",
                "/",
                "--tmpfs",
            ])
            .arg(root.path().join("tree/volume"))
            .arg("--bind")
            .arg(root.path().join("source"))
            .arg(root.path().join("tree/bound"))
            .arg("--")
            .arg(std::env::current_exe().unwrap())
            .args(["--exact", &name, "--nocapture"])
            .env(FIXTURE, root.path())
            .stdin(std::process::Stdio::null())
            .output()
            .expect("start the owned private-mount fixture");
        assert!(
            output.status.success(),
            "private-mount test failed: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    };
    let root = PathBuf::from(root);
    let volume = root.join("tree/volume");
    let bound = root.join("tree/bound");
    seeddesk_atomic_file::write(volume.join("sentinel"), b"volume data").unwrap();
    assert_ne!(
        fs::metadata(&volume).unwrap().dev(),
        fs::metadata(root.join("tree")).unwrap().dev()
    );
    assert_eq!(
        fs::metadata(&bound).unwrap().dev(),
        fs::metadata(root.join("source")).unwrap().dev()
    );
    for selected in [&volume, &bound] {
        let error = remove(selected).unwrap_err();
        assert!(matches!(error, Error::MountBoundary(ref path) if path == selected));
    }
    let error = remove(&root.join("tree")).unwrap_err();
    assert!(matches!(error, Error::MountBoundary(ref path) if path == &volume || path == &bound));
    assert_eq!(fs::read(bound.join("sentinel")).unwrap(), b"bound data");
    assert_eq!(fs::read(volume.join("sentinel")).unwrap(), b"volume data");
    // Selecting ordinary contents inside a mount remains supported, including
    // reaching that parent through a normal symlink.
    fs::create_dir(volume.join("ordinary")).unwrap();
    seeddesk_atomic_file::write(volume.join("ordinary/file"), b"delete this").unwrap();
    let alias = root.join("alias");
    symlink(&volume, &alias).unwrap();
    remove(&alias.join("ordinary")).unwrap();
    assert!(!volume.join("ordinary").exists());
    assert_eq!(fs::read(volume.join("sentinel")).unwrap(), b"volume data");
}

fn held_parent(path: &Path) -> std::fs::File {
    std::fs::File::from(
        open(
            path,
            OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .unwrap(),
    )
}

fn identity(path: &Path) -> (u64, u64) {
    let metadata = fs::symlink_metadata(path).unwrap();
    (metadata.dev(), metadata.ino())
}

#[test]
fn an_own_tree_without_its_own_permissions_is_removed_whole() {
    use std::os::unix::fs::PermissionsExt;
    seeddesk_test_seal::seal_test!();
    let fixture = tempfile::tempdir().unwrap();
    let tree = fixture.path().join("tree");
    fs::create_dir_all(tree.join("read-only/inner")).unwrap();
    fs::create_dir_all(tree.join("closed")).unwrap();
    seeddesk_atomic_file::write(tree.join("read-only/inner/data"), b"data").unwrap();
    seeddesk_atomic_file::write(tree.join("closed/data"), b"data").unwrap();
    seeddesk_atomic_file::write(tree.join("read-only/file"), b"file").unwrap();
    // As an archive leaves them: a folder nobody may write, and one nobody
    // may even read.
    fs::set_permissions(
        tree.join("read-only/inner"),
        fs::Permissions::from_mode(0o555),
    )
    .unwrap();
    fs::set_permissions(tree.join("read-only"), fs::Permissions::from_mode(0o555)).unwrap();
    fs::set_permissions(tree.join("closed"), fs::Permissions::from_mode(0o000)).unwrap();
    fs::set_permissions(&tree, fs::Permissions::from_mode(0o500)).unwrap();
    let parent = held_parent(fixture.path());
    remove_own_directory_at(parent.as_fd(), OsStr::new("tree"), &tree, identity(&tree)).unwrap();
    assert!(fs::symlink_metadata(&tree).is_err());
}

#[test]
fn only_the_verified_directory_is_removed_never_what_took_its_name() {
    seeddesk_test_seal::seal_test!();
    let fixture = tempfile::tempdir().unwrap();
    let tree = fixture.path().join("tree");
    fs::create_dir(&tree).unwrap();
    let verified = identity(&tree);
    let parent = held_parent(fixture.path());
    fs::remove_dir(&tree).unwrap();
    fs::create_dir(fixture.path().join("other")).unwrap();
    fs::create_dir(&tree).unwrap();
    seeddesk_atomic_file::write(tree.join("kept"), b"kept").unwrap();
    if identity(&tree) == verified {
        // The filesystem gave the new directory the old inode; take another.
        fs::rename(&tree, fixture.path().join("reused")).unwrap();
        fs::create_dir(&tree).unwrap();
        seeddesk_atomic_file::write(tree.join("kept"), b"kept").unwrap();
    }
    remove_own_directory_at(parent.as_fd(), OsStr::new("tree"), &tree, verified).unwrap();
    assert_eq!(fs::read(tree.join("kept")).unwrap(), b"kept");
    let keep = fixture.path().join("keep");
    fs::create_dir(&keep).unwrap();
    seeddesk_atomic_file::write(keep.join("sentinel"), b"private").unwrap();
    let linked = fixture.path().join("linked");
    fs::create_dir(&linked).unwrap();
    let linked_identity = identity(&linked);
    fs::remove_dir(&linked).unwrap();
    symlink(&keep, &linked).unwrap();
    remove_own_directory_at(
        parent.as_fd(),
        OsStr::new("linked"),
        &linked,
        linked_identity,
    )
    .unwrap();
    assert!(fs::symlink_metadata(&linked)
        .unwrap()
        .file_type()
        .is_symlink());
    assert_eq!(fs::read(keep.join("sentinel")).unwrap(), b"private");
    remove_own_directory_at(
        parent.as_fd(),
        OsStr::new("absent"),
        &fixture.path().join("absent"),
        verified,
    )
    .unwrap();
}

#[test]
fn a_directory_that_took_the_verified_name_is_neither_opened_up_nor_emptied() {
    use std::os::unix::fs::PermissionsExt;
    seeddesk_test_seal::seal_test!();
    let fixture = tempfile::tempdir().unwrap();
    let tree = fixture.path().join("tree");
    fs::create_dir(&tree).unwrap();
    let verified = identity(&tree);
    fs::rename(&tree, fixture.path().join("moved")).unwrap();
    fs::create_dir(&tree).unwrap();
    seeddesk_atomic_file::write(tree.join("kept"), b"kept").unwrap();
    fs::set_permissions(&tree, fs::Permissions::from_mode(0o500)).unwrap();
    let parent = held_parent(fixture.path());
    remove_own_directory_at(parent.as_fd(), OsStr::new("tree"), &tree, verified).unwrap();
    assert_eq!(
        fs::metadata(&tree).unwrap().mode() & 0o777,
        0o500,
        "its mode is untouched"
    );
    assert_eq!(fs::read(tree.join("kept")).unwrap(), b"kept");
    fs::set_permissions(&tree, fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn a_child_replaced_by_a_link_after_it_was_listed_is_unlinked_and_never_entered() {
    use std::os::unix::fs::PermissionsExt;
    seeddesk_test_seal::seal_test!();
    let fixture = tempfile::tempdir().unwrap();
    let tree = fixture.path().join("tree");
    let child = tree.join("child");
    fs::create_dir_all(&child).unwrap();
    seeddesk_atomic_file::write(child.join("inner"), b"inner").unwrap();
    let keep = fixture.path().join("keep");
    fs::create_dir(&keep).unwrap();
    seeddesk_atomic_file::write(keep.join("sentinel"), b"private").unwrap();
    fs::set_permissions(&keep, fs::Permissions::from_mode(0o500)).unwrap();
    let moved = fixture.path().join("moved");
    let parent = held_parent(fixture.path());
    let mut replaced = false;
    remove_own_with(
        parent.as_fd(),
        OsStr::new("tree"),
        &tree,
        identity(&tree),
        &mut |parent, name| {
            if name.to_bytes() == b"child" && !replaced {
                // Between being listed and being held, the child becomes a
                // link to a directory of this account's that must stay closed.
                replaced = true;
                fs::rename(&child, &moved).unwrap();
                symlink(&keep, &child).unwrap();
            }
            hold_entry(parent, name)
        },
    )
    .unwrap();
    assert!(replaced);
    assert!(fs::symlink_metadata(&tree).is_err());
    assert_eq!(
        fs::metadata(&keep).unwrap().mode() & 0o777,
        0o500,
        "the target was never opened up"
    );
    assert_eq!(fs::read(keep.join("sentinel")).unwrap(), b"private");
    assert_eq!(fs::read(moved.join("inner")).unwrap(), b"inner");
    fs::set_permissions(&keep, fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn a_stopped_removal_keeps_everything_it_had_not_reached_and_counts_what_is_gone() {
    seeddesk_test_seal::seal_test!();
    let fixture = tempfile::tempdir().unwrap();
    let tree = fixture.path().join("tree");
    fs::create_dir_all(tree.join("inner")).unwrap();
    for index in 0..8 {
        seeddesk_atomic_file::write(tree.join(format!("file-{index}")), b"x").unwrap();
        seeddesk_atomic_file::write(tree.join(format!("inner/file-{index}")), b"x").unwrap();
    }
    let left = |root: &Path| {
        let files = |path: &Path| {
            fs::read_dir(path).map_or(0, |entries| {
                entries
                    .filter(|entry| entry.as_ref().unwrap().file_type().unwrap().is_file())
                    .count()
            })
        };
        files(root) + files(&root.join("inner"))
    };
    let cancelled = AtomicBool::new(false);
    let mut gone = 0;
    let error = remove_watched(
        &tree,
        &mut Watch {
            cancelled: &cancelled,
            removed: &mut || {
                gone += 1;
                cancelled.store(gone == 3, Ordering::Relaxed);
            },
        },
    )
    .unwrap_err();
    assert!(matches!(error, Error::Cancelled(path) if path.starts_with(&tree)));
    assert_eq!(gone, 3);
    assert_eq!(left(&tree), 16 - gone);

    cancelled.store(true, Ordering::Relaxed);
    let mut watch = Watch {
        cancelled: &cancelled,
        removed: &mut || unreachable!("nothing is removed once stopped"),
    };
    assert!(matches!(
        remove_watched(&tree, &mut watch),
        Err(Error::Cancelled(path)) if path == tree
    ));
    cancelled.store(false, Ordering::Relaxed);
    let mut rest = 0;
    remove_watched(
        &tree,
        &mut Watch {
            cancelled: &cancelled,
            removed: &mut || rest += 1,
        },
    )
    .unwrap();
    // Sixteen files, the inner folder and the folder itself.
    assert_eq!(gone + rest, 18);
    assert!(!tree.exists());
}
