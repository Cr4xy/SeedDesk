use super::*;
use std::io::{Seek, SeekFrom};
use std::{ffi::OsString, os::unix::ffi::OsStringExt};

fn empty(root: &Path) -> bool {
    fs::read_dir(root).unwrap().next().is_none()
}

#[test]
fn email_attachment_staging_rename_deleted_and_duplicate_name_contracts() {
    // Staging reads pinned object after rename and preserves caller stream offset.
    let inputs = tempfile::tempdir().unwrap();
    let staging = tempfile::tempdir().unwrap();
    let named = inputs.path().join("original.txt");
    seeddesk_atomic_file::write(&named, b"original object bytes").unwrap();
    let mut caller = File::open(&named).unwrap();
    caller.seek(SeekFrom::Start(5)).unwrap();
    let submitted = caller.try_clone().unwrap().into();
    fs::rename(&named, inputs.path().join("renamed.txt")).unwrap();
    seeddesk_atomic_file::write(&named, b"substituted path bytes").unwrap();
    let batch = Batch::stage(staging.path(), vec![submitted], || false).unwrap();
    assert_eq!(
        fs::read(&batch.paths()[0]).unwrap(),
        b"original object bytes"
    );
    assert_eq!((caller.stream_position().unwrap(), batch.bytes()), (5, 21));
    assert_eq!(batch.files()[0].metadata().unwrap().len(), batch.bytes());
    drop(batch);
    assert!(empty(staging.path()));
    assert_eq!(fs::read(named).unwrap(), b"substituted path bytes");

    // Deleted readable regular files keep raw names, bytes, 0400 mode, and survive source removal.
    let inputs = tempfile::tempdir().unwrap();
    let name = OsString::from_vec(b"raw &%?\xFF.txt".to_vec());
    let named = inputs.path().join(&name);
    seeddesk_atomic_file::write(&named, b"the exact bytes").unwrap();
    let submitted = File::open(&named).unwrap();
    fs::remove_file(named).unwrap();
    let consumer = Batch::stage(staging.path(), vec![submitted.into()], || false).unwrap();
    assert_eq!(
        consumer.paths()[0].file_name().unwrap().as_bytes(),
        name.as_bytes()
    );
    assert_eq!(fs::read(&consumer.paths()[0]).unwrap(), b"the exact bytes");
    assert_eq!(
        consumer.files()[0].metadata().unwrap().mode() & 0o777,
        0o400
    );
    assert!(consumer.uris()[0].ends_with("/raw%20%26%25%3F%FF.txt"));
    drop(inputs);
    assert_eq!(fs::read(&consumer.paths()[0]).unwrap(), b"the exact bytes");
    drop(consumer);
    assert!(empty(staging.path()));

    // Duplicate attachment names keep order and separate copies.
    let inputs = tempfile::tempdir().unwrap();
    let mut descriptors: Vec<OwnedFd> = Vec::new();
    for (index, contents) in [b"first".as_slice(), b"second".as_slice()]
        .into_iter()
        .enumerate()
    {
        let dir = inputs.path().join(index.to_string());
        fs::create_dir(&dir).unwrap();
        let path = dir.join("same.txt");
        seeddesk_atomic_file::write(&path, contents).unwrap();
        descriptors.push(File::open(path).unwrap().into());
    }
    descriptors.push(descriptors[0].try_clone().unwrap());
    let batch = Batch::stage(staging.path(), descriptors, || false).unwrap();
    assert_eq!((batch.paths().len(), batch.bytes()), (3, 16));
    for (path, expected) in batch.paths().iter().zip([
        b"first".as_slice(),
        b"second".as_slice(),
        b"first".as_slice(),
    ]) {
        assert_eq!(path.file_name().unwrap(), "same.txt");
        assert_eq!(fs::read(path).unwrap(), expected);
    }
    assert_ne!(batch.paths()[0], batch.paths()[2]);
}

#[test]
fn email_attachment_refusals_cancellation_source_mutation_and_virtual_file_contracts() {
    let inputs = tempfile::tempdir().unwrap();
    let staging = tempfile::tempdir().unwrap();
    let regular = inputs.path().join("regular.txt");
    seeddesk_atomic_file::write(&regular, b"valid file").unwrap();

    // Directory, O_PATH, write-only, and storage reservation refusal leave staging empty.
    assert!(matches!(
        Batch::stage(
            staging.path(),
            vec![
                File::open(&regular).unwrap().into(),
                File::open(inputs.path()).unwrap().into()
            ],
            || false
        ),
        Err(Error::InvalidFile)
    ));
    assert!(empty(staging.path()));
    let opath = File::options()
        .read(true)
        .custom_flags(libc::O_PATH)
        .open(&regular)
        .unwrap();
    assert!(matches!(
        Batch::stage(staging.path(), vec![opath.into()], || false),
        Err(Error::Unreadable)
    ));
    assert!(empty(staging.path()));
    let write_only = File::options().write(true).open(&regular).unwrap();
    assert!(matches!(
        Batch::stage(staging.path(), vec![write_only.into()], || false),
        Err(Error::Unreadable)
    ));
    assert!(empty(staging.path()));

    let large = inputs.path().join("large");
    let replacement = seeddesk_atomic_file::Replacing::create(&large).unwrap();
    replacement.file().set_len(33 * 1024 * 1024).unwrap();
    replacement.commit().unwrap();
    assert_eq!(
        Source::open(File::open(&large).unwrap().into(), 0)
            .unwrap()
            .identity
            .bytes,
        33 * 1024 * 1024
    );

    let mut reserved = 0;
    assert!(matches!(
        Batch::stage_with_reservation(
            staging.path(),
            vec![
                File::open(&regular).unwrap().into(),
                File::open(&regular).unwrap().into()
            ],
            || false,
            |output, bytes| {
                assert_eq!((output.metadata().unwrap().len(), bytes), (0, 10));
                reserved += 1;
                if reserved == 2 {
                    Err(Error::InsufficientStorage)
                } else {
                    Ok(())
                }
            }
        ),
        Err(Error::InsufficientStorage)
    ));
    assert_eq!(reserved, 2);
    assert!(empty(staging.path()));
    assert_eq!(fs::read(&regular).unwrap(), b"valid file");

    // Cancellation and source mutation remove only provisional staging files.
    let mut observations = 0;
    let res = Batch::stage(
        staging.path(),
        vec![File::open(&regular).unwrap().into()],
        || {
            observations += 1;
            observations == 3
        },
    );
    assert!(matches!(res, Err(Error::Cancelled)) && empty(staging.path()));
    assert_eq!(fs::read(&regular).unwrap(), b"valid file");

    observations = 0;
    let res = Batch::stage(
        staging.path(),
        vec![File::open(&regular).unwrap().into()],
        || {
            observations += 1;
            if observations == 3 {
                File::options()
                    .write(true)
                    .open(&regular)
                    .unwrap()
                    .set_len(99)
                    .unwrap();
            }
            false
        },
    );
    assert!(matches!(res, Err(Error::Changed)) && empty(staging.path()));
    assert_eq!(File::open(&regular).unwrap().metadata().unwrap().len(), 99);

    let source = File::open("/proc/self/stat").unwrap();
    assert!(source.metadata().unwrap().is_file() && source.metadata().unwrap().len() == 0);
    assert!(matches!(
        Batch::stage(staging.path(), vec![source.into()], || false),
        Err(Error::Changed)
    ));
    assert!(empty(staging.path()));
}
