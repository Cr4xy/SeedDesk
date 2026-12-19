use super::copy::*;
use super::lifecycle_tests::helpers::write_file;
use crate::tests_prelude::*;
use std::io::{Read, Seek, SeekFrom, Write};

#[track_caller]
fn source_and_dest() -> (TempDir, PathBuf, PathBuf) {
    let temporary = tempfile::tempdir().unwrap();
    let source = temporary.path().join("source");
    let destination = temporary.path().join("destination");
    fs::create_dir(&source).unwrap();
    fs::create_dir(&destination).unwrap();
    (temporary, source, destination)
}

#[test]
fn workspace_copy_preserves_sparse_holes_and_data() {
    let (_temporary, source, destination) = source_and_dest();
    let length = 1024 * 1024 * 1024 + 123;
    let mut input = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(source.join("sparse"))
        .unwrap();
    input.set_len(length).unwrap();
    for offset in [4096, length / 2, length - 8192] {
        input.seek(SeekFrom::Start(offset)).unwrap();
        input.write_all(b"kept data").unwrap();
    }
    input.sync_all().unwrap();
    copy_workspace_contents(&source, &destination).unwrap();
    let mut output = File::open(destination.join("sparse")).unwrap();
    assert_eq!(output.metadata().unwrap().len(), length);
    // Filesystem allocation granularity can differ; a few extents must not
    // turn into a gigabyte of allocated zeros.
    assert!(output.metadata().unwrap().blocks() * 512 < length / 16);
    for offset in [4096, length / 2, length - 8192] {
        output.seek(SeekFrom::Start(offset)).unwrap();
        let mut bytes = [0; 9];
        output.read_exact(&mut bytes).unwrap();
        assert_eq!(&bytes, b"kept data");
    }
    for offset in [0, length / 4, length - 64] {
        output.seek(SeekFrom::Start(offset)).unwrap();
        let mut bytes = [1; 64];
        output.read_exact(&mut bytes).unwrap();
        assert_eq!(bytes, [0; 64]);
    }
}

#[test]
fn workspace_sparse_copy_fallback_skips_zeros_and_rejects_shortened_input() {
    let temporary = tempfile::tempdir().unwrap();
    let mut source = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(temporary.path().join("source"))
        .unwrap();
    let mut destination = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(temporary.path().join("destination"))
        .unwrap();
    let length = 1024 * 1024 + 123;
    source.set_len(length).unwrap();
    source.seek(SeekFrom::Start(4096)).unwrap();
    source.write_all(b"data").unwrap();
    destination.write_all(&[1; 16384]).unwrap(); // A failed extent attempt may have written here.
    copy_sparse_file_scanned(&mut source, &mut destination, length).unwrap();
    assert_eq!(destination.metadata().unwrap().len(), length);
    assert!(destination.metadata().unwrap().blocks() * 512 < length / 16);
    destination.rewind().unwrap();
    let mut expected = vec![0; length as usize];
    expected[4096..4100].copy_from_slice(b"data");
    let mut copied = Vec::new();
    destination.read_to_end(&mut copied).unwrap();
    assert_eq!(copied, expected);
    assert!(copy_sparse_file_scanned(&mut source, &mut destination, length + 1).is_err());
}

#[test]
fn workspace_traversal_accepts_counts_above_the_former_policy_limit() {
    let mut scheduled = 100_000;
    admit_duplicated_workspace_entry(&mut scheduled, "test traversal").unwrap();
    assert_eq!(scheduled, 100_001);
    scheduled = usize::MAX;
    assert!(admit_duplicated_workspace_entry(&mut scheduled, "test traversal").is_err());
}

#[test]
fn workspace_copy_streams_files_above_the_former_size_cap_and_deep_trees() {
    let (_temporary, source, destination) = source_and_dest();
    let mut relative = PathBuf::new();
    for _ in 0..300 {
        relative.push("d");
        fs::create_dir(source.join(&relative)).unwrap();
    }
    relative.push("large");
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(source.join(&relative))
        .unwrap();
    let length = 512 * 1024 * 1024 + 1;
    file.set_len(length).unwrap();
    drop(file);
    copy_workspace_contents(&source, &destination).unwrap();
    assert_eq!(
        fs::metadata(destination.join(&relative)).unwrap().len(),
        length
    );
    assert_eq!(fs::metadata(source.join(&relative)).unwrap().len(), length);
    remove_workspace_entry(&destination).unwrap();
    assert!(!destination.exists());
}

#[test]
fn workspace_copy_replaces_checkout_contents_but_preserves_its_git_pointer() {
    let (_temporary, source, destination) = source_and_dest();
    write_file(source.join("kept"), "new contents");
    fs::create_dir(source.join("nested")).unwrap();
    std::os::unix::fs::symlink("../kept", source.join("nested/link")).unwrap();
    write_file(source.join("target/generated"), "omit");
    write_file(destination.join(".git"), "gitdir: somewhere\n");
    write_file(destination.join("stale/deep/file"), "old");

    copy_workspace_contents(&source, &destination).unwrap();

    assert_eq!(
        fs::read_to_string(destination.join(".git")).unwrap(),
        "gitdir: somewhere\n"
    );
    assert_eq!(
        fs::read_to_string(destination.join("kept")).unwrap(),
        "new contents"
    );
    assert_eq!(
        fs::read_link(destination.join("nested/link")).unwrap(),
        PathBuf::from("../kept")
    );
    assert!(!destination.join("stale").exists());
    assert!(!destination.join("target").exists());
}

#[test]
fn workspace_copy_never_follows_a_directory_replaced_by_a_symlink() {
    let (temporary, source, destination) = source_and_dest();
    let outside = temporary.path().join("outside");
    write_file(source.join("switch/inside"), "inside");
    write_file(outside.join("secret"), "outside");
    write_file(destination.join(".git"), "gitdir: somewhere\n");

    let mut replaced = false;
    let error = copy_workspace_contents_observed(&source, &destination, |relative, observation| {
        if !replaced
            && relative == Path::new("switch")
            && observation == WorkspaceCopyObservation::Inspected
        {
            fs::rename(source.join("switch"), source.join("held")).unwrap();
            std::os::unix::fs::symlink(&outside, source.join("switch")).unwrap();
            replaced = true;
        }
    })
    .unwrap_err();

    assert!(replaced);
    assert!(
        format!("{error:#}").contains("open duplicate source"),
        "{error:#}"
    );
    assert!(
        !destination.join("switch/secret").exists(),
        "a path replacement must never copy through to an external tree"
    );
    assert_eq!(
        fs::read_to_string(outside.join("secret")).unwrap(),
        "outside"
    );
}

#[test]
fn workspace_copy_rejects_an_in_place_file_mutation_during_the_copy() {
    let (_temporary, source, destination) = source_and_dest();
    write_file(source.join("file"), "before!");
    write_file(destination.join(".git"), "gitdir: somewhere\n");

    let mut changed = false;
    let error = copy_workspace_contents_observed(&source, &destination, |relative, observation| {
        if !changed
            && relative == Path::new("file")
            && observation == WorkspaceCopyObservation::FileCopied
        {
            write_file(source.join("file"), "changed");
            changed = true;
        }
    })
    .unwrap_err();

    assert!(changed);
    assert!(
        format!("{error:#}").contains("changed during duplication"),
        "{error:#}"
    );
}

#[test]
fn descriptor_based_publication_cannot_link_a_swapped_stage_name() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("source");
    let displaced = directory.path().join("displaced");
    let destination = directory.path().join("published");
    seeddesk_atomic_file::write(&source, b"exact open inode").unwrap();
    let file = OpenOptions::new().read(true).open(&source).unwrap();
    fs::rename(&source, &displaced).unwrap();
    seeddesk_atomic_file::write(&source, b"path replacement").unwrap();

    hard_link_open_file(&file, &destination, "test descriptor publication").unwrap();
    assert_eq!(fs::read(&destination).unwrap(), b"exact open inode");
    assert_eq!(
        fs::metadata(&destination).unwrap().ino(),
        file.metadata().unwrap().ino()
    );
}
