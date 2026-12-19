use super::*;
use crate::dynamic_launcher::authority::ProcessBirth;
use seeddesk_core::desktop_protocol::DesktopApplicationInstance;

const ENTROPY: &str = "01234567-89ab-4cde-8012-3456789abcde";
const TTL: u64 = 1000;

fn owner(number: u64) -> RuntimeOwner {
    // Deterministic attested facts supplied by the fixture, never wire IDs.
    RuntimeOwner::new(
        OwnerKey::new(format!("principal-{number}"), "namespace".into()).unwrap(),
        "bus-incarnation".into(),
        format!(":1.{number}"),
        Some(DesktopApplicationInstance::Launch { serial: number }),
        Some(ProcessBirth {
            pid: 100,
            start_ticks: 200,
        }),
    )
    .unwrap()
}

fn transfers() -> Transfers {
    Transfers::new(SerialState::default(), TTL).unwrap()
}

fn usage(uploads: usize, downloads: usize, bytes: usize) -> Usage {
    Usage {
        uploads,
        downloads,
        bytes,
    }
}

fn begin_up(
    pool: &mut Transfers,
    now: u64,
    runtime: &RuntimeOwner,
    kind: BlobKind,
    length: usize,
) -> Result<TransferId, Failure> {
    pool.begin_upload(now, runtime, ENTROPY, kind, length as u32)
}

fn begin_down(
    pool: &mut Transfers,
    now: u64,
    runtime: &RuntimeOwner,
    kind: BlobKind,
    length: usize,
) -> Result<DownloadWriter, Failure> {
    pool.begin_download(now, runtime, ENTROPY, kind, length as u32)
}

fn take_icon(
    pool: &mut Transfers,
    now: u64,
    runtime: &RuntimeOwner,
    id: &TransferId,
) -> Result<BlobLease, Failure> {
    pool.take_upload(now, runtime, id.as_str(), BlobKind::Icon)
}

#[track_caller]
fn fill_upload(
    pool: &mut Transfers,
    runtime: &RuntimeOwner,
    kind: BlobKind,
    length: usize,
) -> TransferId {
    let id = begin_up(pool, 0, runtime, kind, length).unwrap();
    let chunk = [0xa5; MAX_CHUNK_BYTES];
    let mut offset = 0;
    while offset < length {
        let count = (length - offset).min(chunk.len());
        assert_eq!(
            pool.upload(0, runtime, id.as_str(), offset as u32, &chunk[..count])
                .unwrap(),
            (offset + count) as u32
        );
        offset += count;
    }
    id
}

#[track_caller]
fn fill_writer(writer: &mut DownloadWriter, length: usize) {
    let chunk = [0xb6; MAX_CHUNK_BYTES];
    let mut written = 0;
    while written < length {
        let count = (length - written).min(chunk.len());
        writer.append(&chunk[..count]).unwrap();
        written += count;
    }
}

#[track_caller]
fn download(
    pool: &mut Transfers,
    runtime: &RuntimeOwner,
    kind: BlobKind,
    length: usize,
) -> TransferId {
    let mut writer = begin_down(pool, 0, runtime, kind, length).unwrap();
    fill_writer(&mut writer, length);
    pool.finish_download(0, runtime, &mut writer).unwrap()
}

#[test]
fn kind_lengths_entropy_and_lifetime_have_exact_bounds() {
    let runtime = owner(1);
    let mut pool = transfers();
    for (kind, maximum) in [
        (BlobKind::Icon, MAX_ICON_BYTES),
        (BlobKind::DesktopEntry, MAX_ENTRY_BYTES),
    ] {
        for length in [0, maximum + 1] {
            assert_eq!(
                begin_up(&mut pool, 0, &runtime, kind, length).unwrap_err(),
                Failure::InvalidLength
            );
            assert_eq!(
                begin_down(&mut pool, 0, &runtime, kind, length).unwrap_err(),
                Failure::InvalidLength
            );
        }
        let id = begin_up(&mut pool, 0, &runtime, kind, maximum).unwrap();
        assert_eq!(pool.usage().bytes, maximum);
        pool.abort_upload(0, &runtime, id.as_str()).unwrap();
        let writer = begin_down(&mut pool, 0, &runtime, kind, maximum).unwrap();
        assert_eq!(pool.usage().bytes, maximum);
        drop(writer);
        assert_eq!(pool.usage(), Usage::default());
    }
    for entropy in [
        "",
        "caller-supplied",
        "0123456789ab-4cde-8012-3456789abcde",
        "g1234567-89ab-4cde-8012-3456789abcde",
    ] {
        assert_eq!(
            pool.begin_upload(0, &runtime, entropy, BlobKind::Icon, 1)
                .unwrap_err(),
            Failure::InvalidEntropy
        );
    }
    for ttl in [0, MAX_INACTIVITY_MS + 1] {
        assert_eq!(
            Transfers::new(SerialState::default(), ttl).unwrap_err(),
            Failure::InvalidLifetime
        );
    }
    let mut maximum = Transfers::new(SerialState::default(), MAX_INACTIVITY_MS).unwrap();
    begin_up(&mut maximum, 7, &runtime, BlobKind::Icon, 1).unwrap();
    assert_eq!(maximum.next_deadline_ms(), Some(7 + MAX_INACTIVITY_MS));
    assert_eq!(maximum.expire(6 + MAX_INACTIVITY_MS).unwrap(), 0);
    assert_eq!(maximum.expire(7 + MAX_INACTIVITY_MS).unwrap(), 1);
}

#[test]
fn uploads_require_exact_order_nonempty_chunks_and_declared_completion() {
    let runtime = owner(1);
    let mut pool = transfers();
    let id = begin_up(&mut pool, 0, &runtime, BlobKind::Icon, MAX_CHUNK_BYTES + 1).unwrap();
    assert_eq!(
        take_icon(&mut pool, 0, &runtime, &id).unwrap_err(),
        Failure::Incomplete
    );
    for (offset, bytes, expected) in [
        (0, vec![], Failure::InvalidChunk),
        (0, vec![0; MAX_CHUNK_BYTES + 1], Failure::InvalidChunk),
        (1, vec![0], Failure::WrongOffset),
        (u32::MAX, vec![0], Failure::OffsetOverflow),
    ] {
        assert_eq!(
            pool.upload(0, &runtime, id.as_str(), offset, &bytes)
                .unwrap_err(),
            expected
        );
    }
    let chunk = [0x1c; MAX_CHUNK_BYTES];
    assert_eq!(
        pool.upload(0, &runtime, id.as_str(), 0, &chunk).unwrap(),
        MAX_CHUNK_BYTES as u32
    );
    for (offset, bytes, expected) in [
        (0, &[2][..], Failure::WrongOffset),
        (MAX_CHUNK_BYTES as u32, &[2, 3][..], Failure::Overfill),
    ] {
        assert_eq!(
            pool.upload(0, &runtime, id.as_str(), offset, bytes)
                .unwrap_err(),
            expected
        );
    }
    assert_eq!(
        pool.upload(0, &runtime, id.as_str(), MAX_CHUNK_BYTES as u32, &[0x2d])
            .unwrap(),
        (MAX_CHUNK_BYTES + 1) as u32
    );
    assert_eq!(
        pool.upload(0, &runtime, id.as_str(), (MAX_CHUNK_BYTES + 1) as u32, &[4])
            .unwrap_err(),
        Failure::Overfill
    );
    assert_eq!(
        pool.take_upload(0, &runtime, id.as_str(), BlobKind::DesktopEntry)
            .unwrap_err(),
        Failure::WrongKind
    );
    let lease = take_icon(&mut pool, 0, &runtime, &id).unwrap();
    assert_eq!(lease.kind(), BlobKind::Icon);
    assert_eq!(&lease.bytes().unwrap()[..MAX_CHUNK_BYTES], &chunk);
    assert_eq!(lease.bytes().unwrap()[MAX_CHUNK_BYTES], 0x2d);
    assert_eq!(
        take_icon(&mut pool, 0, &runtime, &id).unwrap_err(),
        Failure::AlreadyTaken
    );
    assert_eq!(
        pool.upload(0, &runtime, id.as_str(), 0, &[0]).unwrap_err(),
        Failure::AlreadyTaken
    );
    assert_eq!(pool.usage(), usage(1, 0, MAX_CHUNK_BYTES + 1));
    drop(lease);
    assert_eq!(pool.usage(), Usage::default());
    assert_eq!(pool.next_deadline_ms(), None);
}

#[test]
fn upload_worker_handoff_moves_storage_without_copying() {
    fn send_sync<T: Send + Sync>() {}
    send_sync::<BlobLease>();
    send_sync::<DownloadWriter>();
    send_sync::<ReadChunk>();
    let runtime = owner(1);
    let mut pool = transfers();
    let id = fill_upload(&mut pool, &runtime, BlobKind::Icon, MAX_ICON_BYTES);
    let State::Upload(buffer) = &pool.entries[id.as_str()].state else {
        panic!("upload fixture")
    };
    let original = buffer.bytes.as_ptr();
    let lease = take_icon(&mut pool, 0, &runtime, &id).unwrap();
    assert_eq!(lease.bytes().unwrap().as_ptr(), original);
    assert_eq!(lease.bytes().unwrap().len(), MAX_ICON_BYTES);
    assert_eq!(pool.usage().bytes, MAX_ICON_BYTES);
    drop(lease);
    assert_eq!(pool.usage(), Usage::default());
}

#[test]
fn foreign_runtime_fields_cannot_read_write_take_abort_or_release() {
    let runtime = owner(1);
    let mut pool = transfers();
    let upload = fill_upload(&mut pool, &runtime, BlobKind::Icon, 1);
    let output = download(&mut pool, &runtime, BlobKind::Icon, 1);
    let mut variants = vec![owner(2)];
    for field in 0..6 {
        let mut other = runtime.clone();
        match field {
            0 => other.owner.namespace = "other-namespace".into(),
            1 => other.owner.principal_key = "other-principal".into(),
            2 => other.bus_epoch = "another-bus".into(),
            3 => other.unique_sender = ":1.99".into(),
            4 => {
                other.application_instance = Some(DesktopApplicationInstance::Launch { serial: 2 })
            }
            _ => {
                other.process_birth = Some(ProcessBirth {
                    pid: 100,
                    start_ticks: 201,
                })
            }
        }
        variants.push(other);
    }
    let before = pool.usage();
    for other in variants {
        assert_eq!(
            pool.upload(0, &other, upload.as_str(), 1, &[9])
                .unwrap_err(),
            Failure::WrongOwner
        );
        assert_eq!(
            take_icon(&mut pool, 0, &other, &upload).unwrap_err(),
            Failure::WrongOwner
        );
        assert_eq!(
            pool.abort_upload(0, &other, upload.as_str()).unwrap_err(),
            Failure::WrongOwner
        );
        assert_eq!(
            pool.read_blob(0, &other, output.as_str(), 0).unwrap_err(),
            Failure::WrongOwner
        );
        assert_eq!(
            pool.release_blob(0, &other, output.as_str()).unwrap_err(),
            Failure::WrongOwner
        );
        assert_eq!(pool.owner_lost(0, &other).unwrap(), 0);
        assert_eq!(pool.usage(), before);
    }
    assert_eq!(
        take_icon(&mut pool, 0, &runtime, &upload)
            .unwrap()
            .bytes()
            .unwrap(),
        &[0xa5]
    );
    assert_eq!(
        pool.read_blob(0, &runtime, output.as_str(), 0)
            .unwrap()
            .bytes()
            .unwrap(),
        &[0xb6]
    );
}

#[test]
fn serial_ids_prevent_replay_without_spent_id_tombstones() {
    let runtime = owner(1);
    let mut pool = transfers();
    let old = begin_up(&mut pool, 0, &runtime, BlobKind::Icon, 1).unwrap();
    pool.abort_upload(0, &runtime, old.as_str()).unwrap();
    for _ in 0..1000 {
        let id = begin_up(&mut pool, 0, &runtime, BlobKind::Icon, 1).unwrap();
        assert_ne!(id, old);
        assert!(id.as_str().len() <= 128);
        assert!(id
            .as_str()
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b':')));
        assert_eq!(
            pool.upload(0, &runtime, old.as_str(), 0, &[0]).unwrap_err(),
            Failure::UnknownTransfer
        );
        assert_eq!(
            pool.abort_upload(0, &runtime, old.as_str()).unwrap_err(),
            Failure::UnknownTransfer
        );
        pool.abort_upload(0, &runtime, id.as_str()).unwrap();
        assert!(pool.entries.is_empty());
        assert!(lock(&pool.ledger).owners.is_empty());
    }
    let serialized = serde_json::to_vec(&pool.serial_state()).unwrap();
    let snapshot = serde_json::from_slice(&serialized).unwrap();
    let next_expected = pool.serial.next_serial;
    drop(pool);
    let mut restored = Transfers::new(snapshot, TTL).unwrap();
    let id = begin_up(&mut restored, 0, &runtime, BlobKind::Icon, 1).unwrap();
    assert!(id.as_str().ends_with(&format!(":{next_expected:016x}")));
    assert_ne!(id, old);
}

#[test]
fn inactivity_expires_complete_inputs_and_outputs_at_absolute_deadlines() {
    let (runtime, other) = (owner(1), owner(2));
    let mut pool = transfers();
    let id = begin_up(&mut pool, 0, &runtime, BlobKind::Icon, 2).unwrap();
    pool.upload(600, &runtime, id.as_str(), 0, &[1]).unwrap();
    assert_eq!(pool.next_deadline_ms(), Some(1600));
    assert_eq!(
        pool.upload(900, &other, id.as_str(), 1, &[2]).unwrap_err(),
        Failure::WrongOwner
    );
    assert_eq!(
        pool.upload(1000, &runtime, id.as_str(), 0, &[2])
            .unwrap_err(),
        Failure::WrongOffset
    );
    assert_eq!(pool.next_deadline_ms(), Some(1600));
    pool.upload(1200, &runtime, id.as_str(), 1, &[2]).unwrap();
    assert_eq!(pool.next_deadline_ms(), Some(2200));
    assert_eq!(pool.expire(2199).unwrap(), 0);
    assert_eq!(pool.usage().bytes, 2);
    assert_eq!(pool.expire(2200).unwrap(), 1);
    assert_eq!(
        take_icon(&mut pool, 2200, &runtime, &id).unwrap_err(),
        Failure::UnknownTransfer
    );
    assert_eq!(pool.usage(), Usage::default());
    assert_eq!(pool.next_deadline_ms(), None);

    let mut outputs = transfers();
    let output = download(
        &mut outputs,
        &runtime,
        BlobKind::DesktopEntry,
        MAX_ENTRY_BYTES,
    );
    assert_eq!(outputs.expire(TTL - 1).unwrap(), 0);
    assert_eq!(outputs.usage().bytes, MAX_ENTRY_BYTES);
    assert_eq!(outputs.expire(TTL).unwrap(), 1);
    assert_eq!(
        outputs
            .read_blob(TTL, &runtime, output.as_str(), 0)
            .unwrap_err(),
        Failure::UnknownTransfer
    );
    assert_eq!(outputs.usage(), Usage::default());
}

#[test]
fn persistent_owner_and_generation_upload_counts_are_independent() {
    let first = owner(1);
    let mut second_runtime = first.clone();
    second_runtime.bus_epoch = "second-bus".into();
    let (second, third) = (owner(2), owner(3));
    let mut pool = transfers();
    fill_upload(&mut pool, &first, BlobKind::Icon, 1);
    fill_upload(&mut pool, &second_runtime, BlobKind::Icon, 1);
    assert_eq!(
        begin_up(&mut pool, 0, &first, BlobKind::Icon, 1).unwrap_err(),
        Failure::AtCapacity(Capacity::OwnerUploads)
    );
    assert_eq!(pool.owner_usage(&first.owner).uploads, 2);
    fill_upload(&mut pool, &second, BlobKind::Icon, 1);
    fill_upload(&mut pool, &second, BlobKind::Icon, 1);
    assert_eq!(
        begin_up(&mut pool, 0, &third, BlobKind::Icon, 1).unwrap_err(),
        Failure::AtCapacity(Capacity::GenerationUploads)
    );
    assert_eq!(pool.usage().uploads, GENERATION_UPLOADS);
}

#[test]
fn finished_and_worker_downloads_share_independent_owner_and_global_counts() {
    let mut pool = transfers();
    let runtime = owner(1);
    let mut other_runtime = runtime.clone();
    other_runtime.unique_sender = ":1.99".into();
    let output = download(&mut pool, &runtime, BlobKind::Icon, 1);
    let mut writers = Vec::new();
    for _ in 1..OWNER_DOWNLOADS {
        writers.push(begin_down(&mut pool, 0, &other_runtime, BlobKind::Icon, 1).unwrap());
    }
    assert_eq!(
        begin_down(&mut pool, 0, &runtime, BlobKind::Icon, 1).unwrap_err(),
        Failure::AtCapacity(Capacity::OwnerDownloads)
    );
    for number in 2..=4 {
        for _ in 0..OWNER_DOWNLOADS {
            writers.push(begin_down(&mut pool, 0, &owner(number), BlobKind::Icon, 1).unwrap());
        }
    }
    assert_eq!(
        begin_down(&mut pool, 0, &owner(5), BlobKind::Icon, 1).unwrap_err(),
        Failure::AtCapacity(Capacity::GenerationDownloads)
    );
    assert_eq!(pool.usage().downloads, GENERATION_DOWNLOADS);
    pool.release_blob(0, &runtime, output.as_str()).unwrap();
    assert_eq!(pool.usage().downloads, GENERATION_DOWNLOADS - 1);
    drop(writers);
    assert_eq!(pool.usage(), Usage::default());
}

#[test]
fn owner_byte_budget_spans_complete_uploads_workers_and_outputs() {
    let runtime = owner(1);
    let mut pool = transfers();
    let input = fill_upload(&mut pool, &runtime, BlobKind::Icon, MAX_ICON_BYTES);
    let lease = take_icon(&mut pool, 0, &runtime, &input).unwrap();
    let output = download(&mut pool, &runtime, BlobKind::Icon, MAX_ICON_BYTES);
    assert_eq!(pool.owner_usage(&runtime.owner).bytes, OWNER_BYTES);
    assert_eq!(
        begin_up(&mut pool, 0, &runtime, BlobKind::Icon, 1).unwrap_err(),
        Failure::AtCapacity(Capacity::OwnerBytes)
    );
    assert_eq!(
        begin_down(&mut pool, 0, &runtime, BlobKind::Icon, 1).unwrap_err(),
        Failure::AtCapacity(Capacity::OwnerBytes)
    );
    let other = begin_up(&mut pool, 0, &owner(2), BlobKind::Icon, 1).unwrap();
    pool.abort_upload(0, &runtime, input.as_str()).unwrap();
    assert_eq!(pool.owner_usage(&runtime.owner).bytes, OWNER_BYTES);
    assert_eq!(lease.bytes().unwrap_err(), Failure::Cancelled);
    drop(lease);
    assert_eq!(pool.owner_usage(&runtime.owner).bytes, MAX_ICON_BYTES);
    pool.release_blob(0, &runtime, output.as_str()).unwrap();
    assert_eq!(pool.owner_usage(&runtime.owner), Usage::default());
    pool.abort_upload(0, &owner(2), other.as_str()).unwrap();
    assert_eq!(pool.usage(), Usage::default());
}

#[test]
fn generation_byte_budget_is_independent_of_owner_and_count_limits() {
    let mut pool = transfers();
    let mut writers = Vec::new();
    for number in 1..=4 {
        for _ in 0..2 {
            writers.push(
                begin_down(&mut pool, 0, &owner(number), BlobKind::Icon, MAX_ICON_BYTES).unwrap(),
            );
        }
        assert_eq!(pool.owner_usage(&owner(number).owner).bytes, OWNER_BYTES);
    }
    assert_eq!(pool.usage(), usage(0, 8, GENERATION_BYTES));
    assert_eq!(
        begin_down(&mut pool, 0, &owner(5), BlobKind::Icon, 1).unwrap_err(),
        Failure::AtCapacity(Capacity::GenerationBytes)
    );
    assert_eq!(
        begin_up(&mut pool, 0, &owner(5), BlobKind::Icon, 1).unwrap_err(),
        Failure::AtCapacity(Capacity::GenerationBytes)
    );
    drop(writers.pop());
    let input = begin_up(&mut pool, 0, &owner(5), BlobKind::Icon, MAX_ICON_BYTES).unwrap();
    assert_eq!(pool.usage().bytes, GENERATION_BYTES);
    pool.abort_upload(0, &owner(5), input.as_str()).unwrap();
    drop(writers);
    assert_eq!(pool.usage(), Usage::default());
}

#[test]
fn canceled_expired_and_lost_upload_leases_keep_exact_reservations() {
    let runtime = owner(1);
    for action in 0..3 {
        let mut pool = transfers();
        let id = fill_upload(&mut pool, &runtime, BlobKind::Icon, MAX_ICON_BYTES);
        let lease = take_icon(&mut pool, 0, &runtime, &id).unwrap();
        let now = match action {
            0 => {
                pool.abort_upload(0, &runtime, id.as_str()).unwrap();
                0
            }
            1 => {
                pool.expire(TTL).unwrap();
                TTL
            }
            _ => {
                pool.owner_lost(0, &runtime).unwrap();
                0
            }
        };
        assert!(lease.is_cancelled());
        assert_eq!(lease.bytes().unwrap_err(), Failure::Cancelled);
        assert_eq!(pool.usage(), usage(1, 0, MAX_ICON_BYTES));
        assert_eq!(
            take_icon(&mut pool, now, &runtime, &id).unwrap_err(),
            Failure::UnknownTransfer
        );
        let new = begin_up(&mut pool, now, &runtime, BlobKind::Icon, MAX_ICON_BYTES).unwrap();
        assert_eq!(
            begin_up(&mut pool, now, &runtime, BlobKind::Icon, 1).unwrap_err(),
            Failure::AtCapacity(Capacity::OwnerUploads)
        );
        drop(lease);
        assert_eq!(pool.usage(), usage(1, 0, MAX_ICON_BYTES));
        pool.abort_upload(now, &runtime, new.as_str()).unwrap();
        assert_eq!(pool.usage(), Usage::default());
    }
}

#[test]
fn canceled_expired_and_lost_download_workers_cannot_publish_late() {
    let runtime = owner(1);
    for action in 0..3 {
        let mut pool = transfers();
        let mut writer =
            begin_down(&mut pool, 0, &runtime, BlobKind::Icon, MAX_ICON_BYTES).unwrap();
        fill_writer(&mut writer, MAX_ICON_BYTES);
        let id = writer.transfer().clone();
        let now = match action {
            0 => {
                pool.release_blob(0, &runtime, id.as_str()).unwrap();
                0
            }
            1 => {
                pool.expire(TTL).unwrap();
                TTL
            }
            _ => {
                pool.owner_lost(0, &runtime).unwrap();
                0
            }
        };
        assert!(writer.is_cancelled());
        assert_eq!(
            pool.finish_download(now, &runtime, &mut writer)
                .unwrap_err(),
            Failure::Cancelled
        );
        assert_eq!(writer.append(&[1]).unwrap_err(), Failure::Cancelled);
        assert_eq!(
            pool.read_blob(now, &runtime, id.as_str(), 0).unwrap_err(),
            Failure::UnknownTransfer
        );
        assert_eq!(pool.usage(), usage(0, 1, MAX_ICON_BYTES));
        drop(writer);
        assert_eq!(pool.usage(), Usage::default());
        assert_eq!(pool.next_deadline_ms(), None);
    }
}

#[test]
fn download_publication_rejects_incomplete_foreign_and_cross_pool_workers() {
    let runtime = owner(1);
    let mut pool = transfers();
    let mut writer = begin_down(&mut pool, 0, &runtime, BlobKind::Icon, 2).unwrap();
    let id = writer.transfer().clone();
    for bad in [&[][..], &[0; MAX_CHUNK_BYTES + 1][..]] {
        assert_eq!(writer.append(bad).unwrap_err(), Failure::InvalidChunk);
    }
    writer.append(&[1]).unwrap();
    assert_eq!(
        pool.finish_download(0, &runtime, &mut writer).unwrap_err(),
        Failure::Incomplete
    );
    assert_eq!(
        pool.read_blob(0, &runtime, id.as_str(), 0).unwrap_err(),
        Failure::Incomplete
    );
    assert_eq!(writer.append(&[2, 3]).unwrap_err(), Failure::Overfill);
    writer.append(&[2]).unwrap();
    assert_eq!(
        pool.finish_download(0, &owner(2), &mut writer).unwrap_err(),
        Failure::WrongOwner
    );
    let mut foreign = transfers();
    let mut other = begin_down(&mut foreign, 0, &runtime, BlobKind::Icon, 2).unwrap();
    assert_eq!(id, *other.transfer());
    assert_eq!(
        foreign
            .finish_download(0, &runtime, &mut writer)
            .unwrap_err(),
        Failure::UnknownTransfer
    );
    assert_eq!((pool.usage().bytes, foreign.usage().bytes), (2, 2));
    assert_eq!(pool.finish_download(0, &runtime, &mut writer).unwrap(), id);
    assert_eq!(
        pool.finish_download(0, &runtime, &mut writer).unwrap_err(),
        Failure::AlreadyTaken
    );
    other.append(&[3, 4]).unwrap();
    foreign.finish_download(0, &runtime, &mut other).unwrap();
    assert_eq!(
        pool.read_blob(0, &runtime, id.as_str(), 0)
            .unwrap()
            .bytes()
            .unwrap(),
        &[1, 2]
    );
}

#[test]
fn download_cursor_is_single_ordered_and_release_retains_response_storage() {
    let runtime = owner(1);
    let mut pool = transfers();
    let id = download(&mut pool, &runtime, BlobKind::Icon, MAX_CHUNK_BYTES + 1);
    for offset in [1, u32::MAX] {
        assert_eq!(
            pool.read_blob(0, &runtime, id.as_str(), offset)
                .unwrap_err(),
            Failure::WrongOffset
        );
    }
    let first = pool.read_blob(0, &runtime, id.as_str(), 0).unwrap();
    assert_eq!(first.offset(), 0);
    assert_eq!(first.bytes().unwrap().len(), MAX_CHUNK_BYTES);
    assert!(!first.done());
    assert_eq!(
        pool.read_blob(0, &runtime, id.as_str(), 0).unwrap_err(),
        Failure::WrongOffset
    );
    assert_eq!(
        pool.read_blob(0, &owner(2), id.as_str(), MAX_CHUNK_BYTES as u32)
            .unwrap_err(),
        Failure::WrongOwner
    );
    let last = pool
        .read_blob(0, &runtime, id.as_str(), MAX_CHUNK_BYTES as u32)
        .unwrap();
    assert_eq!(last.bytes().unwrap(), &[0xb6]);
    assert!(last.done());
    assert_eq!(
        pool.read_blob(0, &runtime, id.as_str(), (MAX_CHUNK_BYTES + 1) as u32)
            .unwrap_err(),
        Failure::AlreadyRead
    );
    assert_eq!(pool.usage().bytes, MAX_CHUNK_BYTES + 1);
    pool.release_blob(0, &runtime, id.as_str()).unwrap();
    assert_eq!(
        pool.release_blob(0, &runtime, id.as_str()).unwrap_err(),
        Failure::UnknownTransfer
    );
    assert_eq!(first.bytes().unwrap_err(), Failure::Cancelled);
    assert_eq!(pool.usage().bytes, MAX_CHUNK_BYTES + 1);
    drop(first);
    assert_eq!(pool.usage().bytes, MAX_CHUNK_BYTES + 1);
    drop(last);
    assert_eq!(pool.usage(), Usage::default());
}

#[test]
fn maximum_downloads_move_storage_and_read_full_sized_ordered_chunks() {
    let runtime = owner(1);
    let mut pool = transfers();
    for (kind, length) in [
        (BlobKind::Icon, MAX_ICON_BYTES),
        (BlobKind::DesktopEntry, MAX_ENTRY_BYTES),
    ] {
        let mut writer = begin_down(&mut pool, 0, &runtime, kind, length).unwrap();
        fill_writer(&mut writer, length);
        let address = writer.buffer.as_ref().unwrap().bytes.as_ptr();
        let id = pool.finish_download(0, &runtime, &mut writer).unwrap();
        let mut offset = 0;
        while offset < length {
            let chunk = pool
                .read_blob(0, &runtime, id.as_str(), offset as u32)
                .unwrap();
            let bytes = chunk.bytes().unwrap();
            if offset == 0 {
                assert_eq!(bytes.as_ptr(), address);
            }
            assert_eq!(bytes.len(), MAX_CHUNK_BYTES.min(length - offset));
            assert!(bytes.iter().all(|byte| *byte == 0xb6));
            offset += bytes.len();
            assert_eq!(chunk.done(), offset == length);
        }
        assert_eq!(pool.usage().bytes, length);
        pool.release_blob(0, &runtime, id.as_str()).unwrap();
        assert_eq!(pool.usage(), Usage::default());
    }
}

#[test]
fn owner_loss_is_exact_and_canceled_workers_keep_generation_counts_full() {
    let runtime = owner(1);
    let mut other = runtime.clone();
    other.bus_epoch = "replacement-bus".into();
    let mut pool = transfers();
    let id = fill_upload(&mut pool, &runtime, BlobKind::Icon, 1);
    let live = fill_upload(&mut pool, &other, BlobKind::Icon, 1);
    let lease = take_icon(&mut pool, 0, &runtime, &id).unwrap();
    assert_eq!(pool.owner_lost(0, &runtime).unwrap(), 1);
    assert!(lease.is_cancelled());
    assert_eq!(pool.owner_usage(&runtime.owner).uploads, 2);
    assert_eq!(
        take_icon(&mut pool, 0, &other, &live)
            .unwrap()
            .bytes()
            .unwrap(),
        &[0xa5]
    );
    drop(lease);
    assert_eq!(pool.usage(), Usage::default());

    let mut leases = Vec::new();
    for number in 1..=GENERATION_UPLOADS {
        let runtime = owner(number as u64);
        let id = fill_upload(&mut pool, &runtime, BlobKind::Icon, 1);
        leases.push(take_icon(&mut pool, 0, &runtime, &id).unwrap());
        pool.owner_lost(0, &runtime).unwrap();
    }
    assert_eq!(
        begin_up(&mut pool, 0, &owner(20), BlobKind::Icon, 1).unwrap_err(),
        Failure::AtCapacity(Capacity::GenerationUploads)
    );
    assert_eq!(pool.next_deadline_ms(), None);
    drop(leases);
    assert_eq!(pool.usage(), Usage::default());

    let mut writers = Vec::new();
    for number in 1..=GENERATION_DOWNLOADS {
        let runtime = owner(number as u64);
        writers.push(begin_down(&mut pool, 0, &runtime, BlobKind::Icon, 1).unwrap());
        pool.owner_lost(0, &runtime).unwrap();
    }
    assert_eq!(
        begin_down(&mut pool, 0, &owner(20), BlobKind::Icon, 1).unwrap_err(),
        Failure::AtCapacity(Capacity::GenerationDownloads)
    );
    assert_eq!(pool.next_deadline_ms(), None);
    drop(writers);
    assert_eq!(pool.usage(), Usage::default());
}

#[test]
fn rejected_reload_preserves_pool_and_accepted_reload_invalidates_only_transport() {
    let runtime = owner(1);
    let mut pool = transfers();
    let stale = pool.serial_state();
    let id = fill_upload(&mut pool, &runtime, BlobKind::Icon, 1);
    let output = download(&mut pool, &runtime, BlobKind::Icon, 1);
    let before = pool.usage();
    assert_eq!(
        pool.accept_reload(stale).unwrap_err(),
        Failure::InvalidSerialState
    );
    assert_eq!(pool.usage(), before);
    let lease = take_icon(&mut pool, 0, &runtime, &id).unwrap();
    let chunk = pool.read_blob(0, &runtime, output.as_str(), 0).unwrap();
    let mut writer = begin_down(&mut pool, 0, &runtime, BlobKind::Icon, 1).unwrap();
    writer.append(&[3]).unwrap();
    let checkpoint = pool.serial_state();
    let encoded = serde_json::to_string(&checkpoint).unwrap();
    assert_eq!(
        serde_json::from_str::<SerialState>(&encoded).unwrap(),
        checkpoint
    );
    for forbidden in [ENTROPY, runtime.owner.principal_key.as_str(), "bytes"] {
        assert!(!encoded.contains(forbidden));
    }
    pool.accept_reload(checkpoint).unwrap();
    assert_eq!(pool.usage(), usage(1, 2, 3));
    assert_eq!(pool.next_deadline_ms(), None);
    assert_eq!(
        take_icon(&mut pool, 0, &runtime, &id).unwrap_err(),
        Failure::UnknownTransfer
    );
    assert_eq!(chunk.bytes().unwrap_err(), Failure::Cancelled);
    assert_eq!(
        pool.finish_download(0, &runtime, &mut writer).unwrap_err(),
        Failure::Cancelled
    );
    let new = begin_up(&mut pool, 0, &runtime, BlobKind::Icon, 1).unwrap();
    assert_ne!(new, id);
    assert_eq!(
        pool.accept_reload(checkpoint).unwrap_err(),
        Failure::InvalidSerialState
    );
    drop((lease, chunk, writer));
    assert_eq!(pool.usage(), usage(1, 0, 1));
    pool.abort_upload(0, &runtime, new.as_str()).unwrap();
    assert_eq!(pool.usage(), Usage::default());
}

#[test]
fn clock_rollback_deadline_overflow_and_serial_exhaustion_preserve_live_work() {
    let runtime = owner(1);
    let mut pool = transfers();
    let id = begin_up(&mut pool, 100, &runtime, BlobKind::Icon, 1).unwrap();
    let before = pool.serial_state();
    assert_eq!(
        pool.upload(99, &runtime, id.as_str(), 0, &[1]).unwrap_err(),
        Failure::ClockMovedBackwards
    );
    assert_eq!(pool.expire(99).unwrap_err(), Failure::ClockMovedBackwards);
    assert_eq!(pool.serial_state(), before);
    assert_eq!(
        begin_up(&mut pool, u64::MAX, &runtime, BlobKind::Icon, 1).unwrap_err(),
        Failure::DeadlineOverflow
    );
    assert_eq!(pool.serial_state(), before);
    let mut backwards = before;
    backwards.last_now_ms = 99;
    assert_eq!(
        pool.accept_reload(backwards).unwrap_err(),
        Failure::ClockMovedBackwards
    );
    assert_eq!(pool.next_deadline_ms(), Some(100 + TTL));
    pool.serial.next_serial = u64::MAX - 1;
    let last = begin_up(&mut pool, 100, &runtime, BlobKind::Icon, 1).unwrap();
    assert!(last.as_str().ends_with(":fffffffffffffffe"));
    assert_eq!(
        begin_down(&mut pool, 100, &owner(2), BlobKind::Icon, 1).unwrap_err(),
        Failure::SequenceExhausted
    );
    assert_eq!(pool.serial.next_serial, u64::MAX);
    assert_eq!(pool.usage(), usage(2, 0, 2));
    pool.upload(100, &runtime, id.as_str(), 0, &[1]).unwrap();
    assert_eq!(
        take_icon(&mut pool, 100, &runtime, &id)
            .unwrap()
            .bytes()
            .unwrap(),
        &[1]
    );
    for invalid in [
        SerialState {
            next_serial: 0,
            ..SerialState::default()
        },
        SerialState {
            version: 2,
            ..SerialState::default()
        },
    ] {
        assert_eq!(
            Transfers::new(invalid, TTL).unwrap_err(),
            Failure::InvalidSerialState
        );
    }
}

#[test]
fn dropping_pool_cancels_workers_and_debug_output_is_redacted() {
    let runtime = owner(1);
    let mut pool = transfers();
    let id = fill_upload(&mut pool, &runtime, BlobKind::Icon, 1);
    let lease = take_icon(&mut pool, 0, &runtime, &id).unwrap();
    let mut writer = begin_down(&mut pool, 0, &runtime, BlobKind::Icon, 1).unwrap();
    writer.append(&[9]).unwrap();
    let ledger = Arc::clone(&pool.ledger);
    for debug in [
        format!("{pool:?}"),
        format!("{id:?}"),
        format!("{lease:?}"),
        format!("{writer:?}"),
        format!("{:?}", pool.serial_state()),
    ] {
        assert!(debug.contains("<redacted>"));
        assert!(!debug.contains(ENTROPY));
        assert!(!debug.contains(&runtime.owner.principal_key));
    }
    drop(pool);
    assert!(lease.is_cancelled());
    assert!(writer.is_cancelled());
    assert_eq!(lock(&ledger).generation.bytes, 2);
    drop(lease);
    assert_eq!(lock(&ledger).generation.bytes, 1);
    drop(writer);
    assert_eq!(lock(&ledger).generation, Usage::default());
    assert!(lock(&ledger).owners.is_empty());
}
