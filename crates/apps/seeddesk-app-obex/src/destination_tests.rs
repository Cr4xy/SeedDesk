use super::*;
use crate::test_harness::FixtureReservation;
use std::cell::Cell;
use std::fs::{self, OpenOptions};
use std::os::unix::fs::PermissionsExt;

fn publication_fixture() -> (
    seeddesk_app_services::test_support::Directory,
    File,
    File,
    PublishDirectory,
) {
    let scratch = seeddesk_app_services::test_support::Directory::new("obex-publication");
    let source_path = scratch.join("source");
    let destination_path = scratch.join("destination");
    fs::create_dir(&source_path).unwrap();
    fs::set_permissions(&source_path, fs::Permissions::from_mode(0o700)).unwrap();
    fs::create_dir(&destination_path).unwrap();
    seeddesk_atomic_file::write(source_path.join("payload"), b"retained received bytes").unwrap();
    let source = File::open(&source_path).unwrap();
    let payload = OpenOptions::new()
        .read(true)
        .open(source_path.join("payload"))
        .unwrap();
    let destination = PublishDirectory::open(destination_path).unwrap();
    (scratch, source, payload, destination)
}

fn payload_identity(payload: &File) -> FileIdentity {
    let metadata = payload.metadata().unwrap();
    FileIdentity {
        device: metadata.dev(),
        inode: metadata.ino(),
    }
}

fn closed_publication_fixture() -> (
    seeddesk_app_services::test_support::Directory,
    super::super::owned_provider::ControlledRoot,
    super::super::owned_provider::OwnedProvider,
    ClosedStage,
    DirectoryLease,
    Publication,
) {
    use seeddesk_app_services::obex_protocol::{DeviceId, IncomingOffer, ProviderId, RequestId};
    let scratch = seeddesk_app_services::test_support::Directory::new("obex-reservation-retry");
    let base = scratch.join("native");
    let target = scratch.join("chosen");
    fs::create_dir(&base).unwrap();
    fs::set_permissions(&base, fs::Permissions::from_mode(0o700)).unwrap();
    fs::create_dir(&target).unwrap();
    let file = File::open(&target).unwrap();
    let identity = payload_identity(&file);
    let directory = DirectoryLease::from_held(file, identity, 9).unwrap();
    let destination = Destination {
        directory: directory.identity().clone(),
        name: "saved.txt".into(),
    };
    let launch = RequestId {
        owner: 71,
        serial: 1,
    };
    let offer = IncomingOffer {
        transfer: TransferId {
            request: RequestId {
                owner: 72,
                serial: 1,
            },
            provider: ProviderId {
                bus_epoch: 7,
                unique_owner: ":1.30".into(),
            },
            device: DeviceId {
                bluez: ProviderId {
                    bus_epoch: 8,
                    unique_owner: ":1.2".into(),
                },
                adapter_path: "/org/bluez/hci0".into(),
                device_path: "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF".into(),
                address: "AA:BB:CC:DD:EE:FF".into(),
            },
            session_path: "/org/bluez/obex/server/session1".into(),
            transfer_path: "/org/bluez/obex/server/session1/transfer1".into(),
            incarnation: 1,
        },
        authorization_serial: 19,
        consent: launch,
        remote_name: "incoming.txt".into(),
        size: None,
    };
    let (provider, closed, root) = super::super::owned_provider::controlled_closed_stage(
        &base,
        launch,
        &offer,
        &destination,
        b"original closed bytes",
    )
    .unwrap();
    let stage = StageId {
        lease: 11,
        device: closed.identity().device,
        inode: closed.identity().inode,
        bytes: closed.bytes,
    };
    closed.bind_recovery_stage(&stage).unwrap();
    let publication = Publication::new(offer.transfer, stage, destination).unwrap();
    (scratch, root, provider, closed, directory, publication)
}

#[test]
fn received_data_is_never_published_under_a_hidden_name() {
    let (_scratch, _root, _provider, _source, _directory, mut publication) =
        closed_publication_fixture();
    let hidden = Destination {
        name: ".bash_login".into(),
        ..publication.destination.clone()
    };
    assert!(Publication::new(
        publication.transfer.clone(),
        publication.stage.clone(),
        hidden.clone()
    )
    .is_err());
    assert!(publication.retarget(hidden).is_err());
    assert_eq!(publication.destination.name, "saved.txt");
    let plain = Destination {
        name: "bash_login".into(),
        ..publication.destination.clone()
    };
    publication.retarget(plain).unwrap();
}

const RESERVATION_MSG: &str = "controlled retained reservation";

#[test]
fn refused_reservation_cleanup_retains_caps_and_retry_restores_publication() {
    let (scratch, _root, mut provider, mut source, directory, mut publication) =
        closed_publication_fixture();
    rustix::fs::unlinkat(
        source.source_directory(),
        source.source_name(),
        rustix::fs::AtFlags::empty(),
    )
    .unwrap();
    let held = directory.directory.stage().unwrap();
    let identity = payload_identity(held.file());
    publication.reservation_error =
        Some(io::Error::other(FixtureReservation(held, RESERVATION_MSG)));
    let mut redundant = directory.directory.stage().unwrap();
    redundant.write_all(b"partial copy").unwrap();
    publication.copied = 12;
    publication.copy = Some(redundant);
    let refused = publication
        .cleanup_copy_with(|error| {
            let retained = error
                .get_mut()
                .unwrap()
                .downcast_mut::<FixtureReservation>()
                .unwrap();
            assert_eq!(payload_identity(retained.0.file()), identity);
            Err(io::Error::other("reservation remains uncertain"))
        })
        .unwrap_err();
    assert_eq!(refused.to_string(), "reservation remains uncertain");
    assert!(publication.reservation_error.is_some());
    assert_eq!(publication.copied, 12);
    assert_eq!(
        publication
            .copy
            .as_ref()
            .unwrap()
            .file()
            .metadata()
            .unwrap()
            .len(),
        12
    );
    assert!(matches!(
        publication.attempt(&directory, &mut source, &AtomicBool::new(false)),
        PublicationResult::Failed(_)
    ));
    assert_eq!(source.payload().metadata().unwrap().len(), source.bytes);
    publication
        .cleanup_copy_with(|error| {
            let retained = error
                .get_mut()
                .unwrap()
                .downcast_mut::<FixtureReservation>()
                .unwrap();
            assert_eq!(payload_identity(retained.0.file()), identity);
            retained.0.discard()
        })
        .unwrap();
    assert!(publication.reservation_error.is_none());
    assert!(publication.copy.is_none());
    assert_eq!(publication.copied, 0);
    assert!(matches!(
        publication.attempt(&directory, &mut source, &AtomicBool::new(false)),
        PublicationResult::Published { bytes: 21 }
    ));
    assert_eq!(
        fs::read(scratch.join("chosen/saved.txt")).unwrap(),
        b"original closed bytes"
    );
    publication.cleanup_published(&mut source).unwrap();
    publication.cleanup_copy().unwrap();
    drop(source);
    provider.settle().unwrap();
}

#[test]
fn unknown_reservation_failure_is_not_cleared_or_stringified_by_cleanup() {
    let (_scratch, _root, mut provider, mut source, directory, mut publication) =
        closed_publication_fixture();
    let held = directory.directory.stage().unwrap();
    let identity = payload_identity(held.file());
    publication.reservation_error =
        Some(io::Error::other(FixtureReservation(held, RESERVATION_MSG)));
    assert!(publication.cleanup_copy().is_err());
    let retained = publication
        .reservation_error
        .as_ref()
        .unwrap()
        .get_ref()
        .unwrap()
        .downcast_ref::<FixtureReservation>()
        .unwrap();
    assert_eq!(payload_identity(retained.0.file()), identity);
    assert_eq!(retained.0.file().metadata().unwrap().nlink(), 1);
    assert!(publication.cleanup_copy().is_err());
    assert!(matches!(
        publication.attempt(&directory, &mut source, &AtomicBool::new(false)),
        PublicationResult::Failed(_)
    ));
    source.discard().unwrap();
    drop(source);
    provider.settle().unwrap();
}

#[test]
fn payload_sync_failure_prevents_commit_and_preserves_both_publication_paths_for_retry() {
    for copied in [false, true] {
        let (scratch, _root, mut provider, mut source, directory, mut publication) =
            closed_publication_fixture();
        if copied {
            rustix::fs::unlinkat(
                source.source_directory(),
                source.source_name(),
                rustix::fs::AtFlags::empty(),
            )
            .unwrap();
        }
        let original = payload_identity(source.payload());
        let mut syncs = 0;
        let result = publication.attempt_with_sync(
            &directory,
            &mut source,
            &AtomicBool::new(false),
            |file| {
                assert!(
                    file.metadata()?.is_file(),
                    "no namespace commit may precede the payload sync"
                );
                syncs += 1;
                if syncs == if copied { 2 } else { 1 } {
                    Err(io::Error::other("controlled payload sync refusal"))
                } else {
                    file.sync_all()
                }
            },
        );
        assert!(matches!(result, PublicationResult::Failed(_)));
        assert!(publication.receipt.is_none());
        assert!(!publication.namespace_synced);
        assert!(!scratch.join("chosen/saved.txt").exists());
        assert_eq!(payload_identity(source.payload()), original);
        let mut bytes = [0; 21];
        source.payload().read_exact_at(&mut bytes, 0).unwrap();
        assert_eq!(&bytes, b"original closed bytes");
        let copy_identity = publication.copy.as_ref().map(NewFile::file_identity);
        assert_eq!(copy_identity.is_some(), copied);
        if copied {
            assert_eq!(publication.copied, 21);
        }
        assert!(matches!(
            publication.attempt(&directory, &mut source, &AtomicBool::new(false)),
            PublicationResult::Published { bytes: 21 }
        ));
        assert!(publication.namespace_synced);
        if let Some(identity) = copy_identity {
            assert_eq!(publication.receipt.as_ref().unwrap().file, identity);
        }
        publication.cleanup_published(&mut source).unwrap();
        assert_eq!(
            fs::read(scratch.join("chosen/saved.txt")).unwrap(),
            b"original closed bytes"
        );
        drop(source);
        provider.settle().unwrap();
    }
}

#[test]
fn committed_directory_sync_refusal_keeps_receipt_and_original_through_stop_and_retry() {
    for copied in [false, true] {
        let (scratch, _root, mut provider, mut source, directory, mut publication) =
            closed_publication_fixture();
        if copied {
            rustix::fs::unlinkat(
                source.source_directory(),
                source.source_name(),
                rustix::fs::AtFlags::empty(),
            )
            .unwrap();
        }
        let chosen = directory.directory.identity();
        let held_directory = Arc::downgrade(&directory.directory);
        let stopped = AtomicBool::new(false);
        let mut namespace_attempts = 0;
        assert!(matches!(
            publication.attempt_with_sync(&directory, &mut source, &stopped, |file| {
                if file.metadata()?.is_dir() {
                    namespace_attempts += 1;
                    assert!(scratch.join("chosen/saved.txt").exists());
                    Err(io::Error::other(
                        "controlled committed directory sync refusal",
                    ))
                } else {
                    file.sync_all()
                }
            }),
            PublicationResult::Published { bytes: 21 }
        ));
        assert_eq!(namespace_attempts, 1);
        assert!(!publication.namespace_synced);
        let receipt = publication.receipt.clone().unwrap();
        assert_eq!(
            receipt.file,
            payload_identity(&File::open(scratch.join("chosen/saved.txt")).unwrap())
        );
        stopped.store(true, Ordering::Release);
        assert!(matches!(
            publication.attempt_with_sync(&directory, &mut source, &stopped, |_| {
                panic!("the cached irreversible commit must win Stop without republishing")
            }),
            PublicationResult::Published { bytes: 21 }
        ));
        drop(directory);
        assert!(held_directory.upgrade().is_some());
        let moved = scratch.join("moved-chosen");
        fs::rename(scratch.join("chosen"), &moved).unwrap();
        fs::create_dir(scratch.join("chosen")).unwrap();
        let result = publication.cleanup_published_with_sync(&mut source, |file| {
            assert_eq!(payload_identity(file), chosen);
            Err(io::Error::other("directory sync still refused"))
        });
        assert!(result.is_err());
        assert!(!publication.namespace_synced);
        assert_eq!(publication.receipt.as_ref(), Some(&receipt));
        assert_ne!(source.source_directory().metadata().unwrap().nlink(), 0);
        let mut bytes = [0; 21];
        source.payload().read_exact_at(&mut bytes, 0).unwrap();
        assert_eq!(&bytes, b"original closed bytes");
        let original_directory = source.source_directory().try_clone().unwrap();
        publication
            .cleanup_published_with_sync(&mut source, |file| {
                assert_eq!(payload_identity(file), chosen);
                assert_ne!(original_directory.metadata()?.nlink(), 0);
                file.sync_all()
            })
            .unwrap();
        assert!(publication.namespace_synced);
        assert_eq!(publication.receipt.as_ref(), Some(&receipt));
        assert_eq!(source.source_directory().metadata().unwrap().nlink(), 0);
        assert_eq!(
            fs::read(moved.join("saved.txt")).unwrap(),
            b"original closed bytes"
        );
        assert!(fs::read_dir(scratch.join("chosen"))
            .unwrap()
            .next()
            .is_none());
        publication.cleanup_published(&mut source).unwrap();
        drop(publication);
        assert!(held_directory.upgrade().is_none());
        drop(original_directory);
        drop(source);
        provider.settle().unwrap();
    }
}

#[test]
fn unlinked_received_data_is_streamed_from_the_held_file_without_overwrite() {
    let (scratch, source, payload, destination) = publication_fixture();
    let identity = payload_identity(&payload);
    let bytes = payload.metadata().unwrap().len();
    fs::remove_file(scratch.join("source/payload")).unwrap();
    assert_eq!(payload.metadata().unwrap().nlink(), 0);
    assert!(try_publish_held(
        &destination,
        &source,
        OsStr::new("payload"),
        &payload,
        identity,
        bytes,
        "saved.txt"
    )
    .unwrap()
    .is_none());
    let mut copy = destination.stage().unwrap();
    let mut copied = 0;
    assert!(copy_held(
        &payload,
        &mut copy,
        &mut copied,
        bytes,
        &AtomicBool::new(false)
    )
    .unwrap());
    assert_eq!(copied, bytes);
    seeddesk_atomic_file::write(scratch.join("destination/saved.txt"), b"existing").unwrap();
    assert_eq!(
        copy.publish("saved.txt").unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    assert_eq!(
        fs::read(scratch.join("destination/saved.txt")).unwrap(),
        b"existing"
    );
    let receipt = copy.publish("saved-copy.txt").unwrap();
    assert_eq!(receipt.bytes, bytes);
    assert_eq!(
        fs::read(scratch.join("destination/saved-copy.txt")).unwrap(),
        b"retained received bytes"
    );
    copy.discard().unwrap();
}

#[test]
fn linked_source_collision_replacement_and_wrong_receipt_do_not_authorize_copy() {
    let (scratch, source, payload, destination) = publication_fixture();
    let identity = payload_identity(&payload);
    let bytes = payload.metadata().unwrap().len();
    seeddesk_atomic_file::write(scratch.join("destination/saved.txt"), b"existing").unwrap();
    assert_eq!(
        try_publish_held(
            &destination,
            &source,
            OsStr::new("payload"),
            &payload,
            identity,
            bytes,
            "saved.txt"
        )
        .unwrap_err()
        .kind(),
        io::ErrorKind::AlreadyExists
    );
    fs::rename(scratch.join("source/payload"), scratch.join("source/moved")).unwrap();
    seeddesk_atomic_file::write(scratch.join("source/payload"), b"replacement").unwrap();
    assert!(try_publish_held(
        &destination,
        &source,
        OsStr::new("payload"),
        &payload,
        identity,
        bytes,
        "other.txt"
    )
    .is_err());
    fs::remove_file(scratch.join("source/moved")).unwrap();
    assert!(try_publish_held(
        &destination,
        &source,
        OsStr::new("payload"),
        &payload,
        FileIdentity {
            inode: identity.inode.wrapping_add(1),
            ..identity
        },
        bytes,
        "other.txt"
    )
    .is_err());
    assert!(!scratch.join("destination/other.txt").exists());
    assert_eq!(
        fs::read(scratch.join("source/payload")).unwrap(),
        b"replacement"
    );
}

fn read_from(source: &[u8], buffer: &mut [u8], offset: u64) -> io::Result<usize> {
    let remaining = &source[offset as usize..];
    let count = remaining.len().min(buffer.len());
    buffer[..count].copy_from_slice(&remaining[..count]);
    Ok(count)
}

#[test]
fn a_cross_filesystem_copy_streams_with_bounded_reads_and_partial_writes() {
    let source: Vec<_> = (0..200_000).map(|n| (n % 251) as u8).collect();
    let mut target = Vec::new();
    let mut copied = 0;
    let mut largest = 0;
    assert!(copy_stream(
        |buffer, offset| {
            largest = largest.max(buffer.len());
            read_from(&source, buffer, offset)
        },
        |buffer| {
            let count = buffer.len().min(137);
            target.extend_from_slice(&buffer[..count]);
            Ok(count)
        },
        &mut copied,
        source.len() as u64,
        || false,
    )
    .unwrap());
    assert_eq!(copied, source.len() as u64);
    assert_eq!(target, source);
    assert_eq!(largest, 64 * 1024);
}

#[test]
fn a_failed_copy_retries_at_the_last_successfully_written_byte() {
    let source = b"received data retained through a write failure";
    let mut target = Vec::new();
    let mut copied = 0;
    let mut writes = 0;
    let failure = copy_stream(
        |buffer, offset| read_from(source, buffer, offset),
        |buffer| {
            writes += 1;
            if writes == 3 {
                return Err(io::Error::other("injected write failure"));
            }
            let count = buffer.len().min(7);
            target.extend_from_slice(&buffer[..count]);
            Ok(count)
        },
        &mut copied,
        source.len() as u64,
        || false,
    )
    .unwrap_err();
    assert_eq!(failure.to_string(), "injected write failure");
    assert_eq!(copied, 14);
    assert_eq!(target, source[..14]);
    assert!(copy_stream(
        |buffer, offset| read_from(source, buffer, offset),
        |buffer| {
            target.extend_from_slice(buffer);
            Ok(buffer.len())
        },
        &mut copied,
        source.len() as u64,
        || false,
    )
    .unwrap());
    assert_eq!(target, source);
}

#[test]
fn cancellation_preserves_the_exact_written_prefix_without_further_reads() {
    let source = b"cancelled while copying";
    let mut target = Vec::new();
    let written = Cell::new(0);
    let mut copied = 0;
    assert!(!copy_stream(
        |buffer, offset| read_from(source, buffer, offset),
        |buffer| {
            let count = buffer.len().min(5);
            target.extend_from_slice(&buffer[..count]);
            written.set(written.get() + count);
            Ok(count)
        },
        &mut copied,
        source.len() as u64,
        || written.get() >= 5,
    )
    .unwrap());
    assert_eq!(copied, 5);
    assert_eq!(target, source[..5]);
    assert!(!copy_stream(
        |_, _| panic!("stopped work must not read"),
        |_| panic!("stopped work must not write"),
        &mut copied,
        source.len() as u64,
        || true,
    )
    .unwrap());
    assert_eq!(copied, 5);
}

#[test]
fn short_source_zero_write_and_interruptions_keep_accounting_exact() {
    let mut copied = 0;
    assert_eq!(
        copy_stream(|_, _| Ok(0), |_| unreachable!(), &mut copied, 1, || false)
            .unwrap_err()
            .kind(),
        io::ErrorKind::UnexpectedEof
    );
    assert_eq!(copied, 0);
    assert_eq!(
        copy_stream(
            |buffer, _| {
                buffer[0] = 1;
                Ok(1)
            },
            |_| Ok(0),
            &mut copied,
            1,
            || false
        )
        .unwrap_err()
        .kind(),
        io::ErrorKind::WriteZero
    );
    assert_eq!(copied, 0);
    let mut reads = 0;
    let mut writes = 0;
    assert!(copy_stream(
        |buffer, _| {
            reads += 1;
            if reads == 1 {
                return Err(io::ErrorKind::Interrupted.into());
            }
            buffer[0] = 9;
            Ok(1)
        },
        |buffer| {
            writes += 1;
            if writes == 1 {
                return Err(io::ErrorKind::Interrupted.into());
            }
            assert_eq!(buffer, [9]);
            Ok(1)
        },
        &mut copied,
        1,
        || false,
    )
    .unwrap());
    assert_eq!(copied, 1);
}
