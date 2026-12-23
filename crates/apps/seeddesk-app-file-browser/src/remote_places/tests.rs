use super::*;
use crate::test_helpers::{gvfs_capabilities, gvfs_handle, Directory};

const SERVICE: &str = "11111111111111111111111111111111";

fn page(
    entries: Vec<wire::Entry>,
    cursor: Option<wire::ListingCursor>,
    completeness: wire::Completeness,
) -> wire::Enumeration {
    wire::Enumeration {
        object: object(),
        entries,
        cursor,
        completeness,
    }
}

fn empty_snapshot() -> wire::Snapshot {
    reply(page(Vec::new(), None, wire::Completeness::Complete)).snapshot
}

#[test]
fn cancelled_page_completion_cannot_end_the_replacement_scans_lease() {
    use std::os::fd::AsFd;
    let custody = ScanCustody::default();
    custody.select(1);
    let cancelled = AtomicBool::new(false);
    let mut ended_peer = None;
    let mut replacement_peer = None;
    let answer = list_scoped(
        Path::new("/mapped"),
        &object(),
        &|| cancelled.load(Ordering::Relaxed),
        1,
        &custody,
        |request, peer| {
            assert!(matches!(
                request,
                wire::Request::EnumerateLeased { cursor: None, .. }
            ));
            ended_peer = Some(std::os::unix::net::UnixStream::from(
                peer.unwrap().as_fd().try_clone_to_owned().unwrap(),
            ));
            custody.select(2);
            let (replacement, peer) = wire::Lease::pair().unwrap();
            replacement_peer = Some(std::os::unix::net::UnixStream::from(peer));
            assert!(custody.hold(2, std::sync::Arc::new(replacement)));
            cancelled.store(true, Ordering::Relaxed);
            Ok(reply(page(
                vec![entry("first")],
                Some(wire::ListingCursor {
                    handle: gvfs_handle(SERVICE, '3', 2),
                    offset: 1,
                }),
                wire::Completeness::Partial { failure: None },
            )))
        },
    )
    .unwrap();
    assert_eq!(answer, None);
    let ended = |peer: &std::os::unix::net::UnixStream| {
        seeddesk_wait::ready(peer, seeddesk_wait::Interest::Ended, &seeddesk_wait::Now).unwrap()
    };
    assert!(ended(ended_peer.as_ref().unwrap()));
    assert!(!ended(replacement_peer.as_ref().unwrap()));
    custody.release(1);
    assert!(!ended(replacement_peer.as_ref().unwrap()));
    custody.release(2);
    assert!(ended(replacement_peer.as_ref().unwrap()));
    let (stale, peer) = wire::Lease::pair().unwrap();
    let peer = std::os::unix::net::UnixStream::from(peer);
    assert!(!custody.hold(1, std::sync::Arc::new(stale)));
    assert!(ended(&peer));
}

#[test]
fn final_page_and_transport_or_validation_errors_end_scan_custody() {
    use std::os::fd::AsFd;
    for outcome in 0..3 {
        let custody = ScanCustody::default();
        custody.select(1);
        let mut observed = None;
        let result = list_scoped(
            Path::new("/mapped"),
            &object(),
            &|| false,
            1,
            &custody,
            |_, peer| {
                observed = Some(std::os::unix::net::UnixStream::from(
                    peer.unwrap().as_fd().try_clone_to_owned().unwrap(),
                ));
                if outcome == 1 {
                    return Err("The reply was lost.".into());
                }
                let entries = if outcome == 2 {
                    vec![entry("same"), entry("same")]
                } else {
                    vec![entry("one")]
                };
                Ok(reply(page(entries, None, wire::Completeness::Complete)))
            },
        );
        assert_eq!(result.is_ok(), outcome == 0);
        assert!(seeddesk_wait::ready(
            observed.as_ref().unwrap(),
            seeddesk_wait::Interest::Ended,
            &seeddesk_wait::Now
        )
        .unwrap());
    }
}

fn object() -> wire::ObjectRef {
    wire::ObjectRef {
        mount: gvfs_handle(SERVICE, '2', 1),
        relative_path: "chosen".into(),
    }
}

fn mount(transport: wire::Transport) -> wire::Mount {
    wire::Mount {
        handle: object().mount,
        device: None,
        title: "Place".into(),
        transport,
        readiness: wire::Readiness::Ready,
        actual_root: Some(PathBuf::from("/mapped/selected")),
        challenge: None,
        capabilities: gvfs_capabilities(),
    }
}

fn reply(page: wire::Enumeration) -> wire::Reply {
    wire::Reply {
        snapshot: wire::Snapshot {
            service: object().mount.service,
            revision: 1,
            readiness: wire::Readiness::Ready,
            bridge: None,
            devices: Vec::new(),
            discovery: wire::Completeness::Complete,
            mounts: Vec::new(),
            imports: Vec::new(),
        },
        failure: None,
        mount: None,
        enumeration: Some(page),
        import: None,
    }
}

fn entry(name: &str) -> wire::Entry {
    wire::Entry {
        name: name.into(),
        display_name: name.into(),
        kind: wire::ObjectKind::File,
        size: Some(3),
        modified: None,
    }
}

#[test]
fn exact_selected_root_mapping_is_shared_across_transports_and_camera_open_stays_local_only() {
    for transport in [
        wire::Transport::Mtp,
        wire::Transport::Gphoto,
        wire::Transport::Smb,
        wire::Transport::Dav,
        wire::Transport::Davs,
    ] {
        let place = Place::of(&mount(transport));
        assert_eq!(
            place
                .object(Path::new("/mapped/selected/folder/file"))
                .unwrap()
                .relative_path,
            "folder/file"
        );
        assert!(place.object(Path::new("/mapped/sibling/file")).is_none());
        assert!(place
            .object(Path::new("/mapped/selected/../sibling/file"))
            .is_none());
        assert_eq!(place.readable_path(), transport != wire::Transport::Gphoto);
    }
    let mut native_only = mount(wire::Transport::Gphoto);
    native_only.actual_root = None;
    let place = Place::of(&native_only);
    assert!(place.root.to_str().unwrap().starts_with("remote://"));
    assert!(!place.readable_path());
    assert_eq!(
        place
            .object(&place.root.join("photo.jpg"))
            .unwrap()
            .relative_path,
        "photo.jpg"
    );
}

#[test]
fn retained_cursor_pages_cannot_upgrade_a_partial_listing_or_adopt_another_object() {
    let cursor = wire::ListingCursor {
        handle: gvfs_handle(SERVICE, '3', 1),
        offset: 1,
    };
    let pages = vec![
        page(
            vec![entry("one")],
            Some(cursor.clone()),
            wire::Completeness::Partial {
                failure: Some(wire::Failure::new(
                    wire::FailureKind::Io,
                    "One object could not be read",
                )),
            },
        ),
        page(vec![entry("two")], None, wire::Completeness::Complete),
    ];
    let mut pages = pages.into_iter();
    let mut seen = Vec::new();
    let listing = list_with(
        Path::new("/mapped/chosen"),
        &object(),
        &|| false,
        |request| {
            let wire::Request::Enumerate { cursor, .. } = request else {
                panic!("wrong request")
            };
            seen.push(cursor.clone());
            Ok(reply(pages.next().unwrap()))
        },
    )
    .unwrap()
    .unwrap();
    assert_eq!(seen, vec![None, Some(cursor)]);
    assert_eq!(listing.entries.len(), 2);
    assert!(matches!(
        listing.completeness,
        wire::Completeness::Partial { .. }
    ));
    let mut foreign = object();
    foreign.mount.epoch += 1;
    assert!(
        list_with(Path::new("/mapped/chosen"), &object(), &|| false, |_| Ok(
            reply(wire::Enumeration {
                object: foreign.clone(),
                entries: Vec::new(),
                cursor: None,
                completeness: wire::Completeness::Complete
            })
        ))
        .is_err()
    );
}

#[test]
fn listing_cancellation_and_duplicate_names_never_certify_an_empty_or_complete_folder() {
    let cancelled = list_with(Path::new("/mapped"), &object(), &|| true, |_| {
        panic!("cancelled enumeration must not start")
    });
    assert_eq!(cancelled.unwrap(), None);
    let duplicate = page(
        vec![entry("same"), entry("same")],
        None,
        wire::Completeness::Complete,
    );
    assert!(
        list_with(Path::new("/mapped"), &object(), &|| false, |_| Ok(reply(
            duplicate.clone()
        )))
        .is_err()
    );
    let mut escaping = entry("../outside");
    escaping.kind = wire::ObjectKind::Directory;
    assert!(
        list_with(Path::new("/mapped"), &object(), &|| false, |_| Ok(reply(
            page(vec![escaping.clone()], None, wire::Completeness::Complete)
        )))
        .is_err()
    );
}

#[test]
fn caller_directory_descriptor_survives_path_replacement_and_refuses_symlink_destinations() {
    use std::os::unix::fs::MetadataExt;
    let scratch = Directory::new("held-import-destination");
    let chosen = scratch.path.join("chosen");
    let moved = scratch.path.join("retained");
    std::fs::create_dir(&chosen).unwrap();
    let held = destination_directory(&chosen).unwrap();
    let inode = held.metadata().unwrap().ino();
    std::fs::rename(&chosen, &moved).unwrap();
    std::fs::create_dir(&chosen).unwrap();
    assert_eq!(inode, held.metadata().unwrap().ino());
    let sink = rustix::fs::openat(
        &held,
        "proof",
        rustix::fs::OFlags::WRONLY | rustix::fs::OFlags::CREATE | rustix::fs::OFlags::EXCL,
        rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
    )
    .unwrap();
    drop(sink);
    assert!(moved.join("proof").is_file());
    assert!(!chosen.join("proof").exists());
    let alias = scratch.path.join("alias");
    std::os::unix::fs::symlink(&moved, &alias).unwrap();
    assert!(destination_directory(&alias).is_err());
}

#[test]
fn native_actions_wait_for_terminal_mount_or_disconnect_and_reject_replaced_subjects() {
    let device = object().mount;
    let mut mounted = mount(wire::Transport::Mtp);
    mounted.device = Some(device.clone());
    mounted.handle.id = "44444444444444444444444444444444".into();
    let mut current = reply(page(Vec::new(), None, wire::Completeness::Complete));
    current.enumeration = None;
    current.mount = Some(mounted.handle.clone());
    current.snapshot.mounts = vec![mounted.clone()];
    current.snapshot.devices = vec![wire::Device {
        handle: device.clone(),
        title: "Phone".into(),
        transport: wire::Transport::Mtp,
        can_mount: true,
        usb: None,
        capabilities: mounted.capabilities.clone(),
        failure: None,
    }];
    let mut starting = current.clone();
    starting.snapshot.mounts[0].readiness = wire::Readiness::Starting;
    let operation = Operation {
        identity: 1,
        device: device.clone(),
        intent: Intent::Open,
    };
    let mut answers = [starting, current.clone()].into_iter();
    let mut calls = Vec::new();
    let mut waits = 0;
    let done = operate_with(
        &operation,
        |request| {
            calls.push(request.clone());
            Ok(answers.next().unwrap())
        },
        || waits += 1,
    )
    .unwrap();
    assert_eq!(waits, 1);
    assert_eq!(calls.len(), 2);
    assert!(matches!(calls[0], wire::Request::Mount { .. }));
    assert!(matches!(calls[1], wire::Request::Snapshot));
    assert_eq!(done.root, mounted.actual_root);
    let mut retired = current.clone();
    retired.snapshot.mounts.clear();
    retired.snapshot.revision += 1;
    let operation = Operation {
        intent: Intent::Disconnect(mounted.handle.clone()),
        ..operation.clone()
    };
    let mut answers = [current.clone(), retired].into_iter();
    let done = operate_with(&operation, |_| Ok(answers.next().unwrap()), || {}).unwrap();
    assert!(done.snapshot.mounts.is_empty());
    assert!(done.root.is_none());
    let mut failed = current.clone();
    failed.snapshot.mounts[0].readiness = wire::Readiness::Failed {
        failure: wire::Failure::new(wire::FailureKind::Busy, "Still in use"),
    };
    assert!(operate_with(
        &operation,
        |_| Ok(failed.clone()),
        || panic!("a failed disconnect is terminal")
    )
    .unwrap()
    .failure
    .is_some());
    let mut replaced = current;
    replaced.snapshot.devices[0].handle.epoch += 1;
    replaced.snapshot.mounts[0].device = Some(replaced.snapshot.devices[0].handle.clone());
    let operation = Operation {
        intent: Intent::Open,
        ..operation
    };
    assert!(operate_with(
        &operation,
        |_| Ok(replaced.clone()),
        || panic!("foreign subject must not wait")
    )
    .is_err());
}

#[test]
fn prepared_file_policy_shares_exact_historical_source_and_all_copy_move_refusals() {
    use crate::app::Request;
    use FileRequestRefusal::{ImportFile, ImportSingle, ReadOnly};
    let mut snapshot = empty_snapshot();
    snapshot.mounts = vec![mount(wire::Transport::Smb)];
    let mut state = State::default();
    let observe = |state: &mut State, snapshot: &wire::Snapshot| {
        state.observe(
            &removable::Snapshot {
                gvfs: Some(snapshot.clone()),
                ..Default::default()
            },
            true,
        );
    };
    observe(&mut state, &snapshot);
    let policy = state.file_request_policy();
    observe(&mut state, &snapshot);
    assert!(policy.same_source(&state.file_request_policy()));
    snapshot.mounts.clear();
    snapshot.revision += 1;
    observe(&mut state, &snapshot);
    state.unavailable();
    assert!(
        policy.same_source(&state.file_request_policy()),
        "owner loss cannot forget roots"
    );
    let local = PathBuf::from("/local");
    let remote = PathBuf::from("/mapped/selected/folder/../file");
    let mut from = (0..6000)
        .map(|index| local.join(format!("item-{index}")))
        .collect::<Vec<_>>();
    from.push(remote.clone());
    for (request, expected) in [
        (
            Request::Copy {
                from: remote.clone(),
                into: local.clone(),
            },
            ImportFile,
        ),
        (
            Request::CopyMany {
                from: from.clone(),
                into: local.clone(),
            },
            ImportSingle,
        ),
        (
            Request::Move {
                from: remote.clone(),
                into: local.clone(),
            },
            ReadOnly,
        ),
        (
            Request::MoveMany {
                from: from.clone(),
                into: local.clone(),
            },
            ReadOnly,
        ),
        (
            Request::Copy {
                from: local.clone(),
                into: remote.clone(),
            },
            ReadOnly,
        ),
        (
            Request::CopyMany {
                from: vec![local.clone()],
                into: remote.clone(),
            },
            ReadOnly,
        ),
        (
            Request::Move {
                from: local.clone(),
                into: remote.clone(),
            },
            ReadOnly,
        ),
        (
            Request::MoveMany {
                from: vec![local.clone()],
                into: remote,
            },
            ReadOnly,
        ),
    ] {
        assert_eq!(policy.refusal(&request), Some(expected), "{request:?}");
    }
    assert_eq!(
        policy.refusal(&Request::CopyMany {
            from: vec![PathBuf::from("/mapped-neighbour/file")],
            into: local.clone(),
        }),
        None
    );
    assert_eq!(
        policy.refusal(&Request::MoveMany {
            from: vec![PathBuf::from("remote://owner/object")],
            into: local,
        }),
        Some(ReadOnly)
    );
    let mut added = mount(wire::Transport::Smb);
    added.actual_root = Some(PathBuf::from("/new-root"));
    snapshot.mounts.push(added);
    snapshot.revision += 1;
    observe(&mut state, &snapshot);
    let replacement = state.file_request_policy();
    assert!(!policy.same_source(&replacement));
    snapshot.mounts.clear();
    snapshot.revision += 1;
    observe(&mut state, &snapshot);
    assert!(replacement.same_source(&state.file_request_policy()));
    assert!(
        !policy.same_source(&state.file_request_policy()),
        "returning to an empty live list cannot restore old authority"
    );
}

#[test]
fn posix_worker_copy_fence_retains_projection_roots_after_logical_mount_retirement() {
    use crate::app::Request;
    let mounted = mount(wire::Transport::Smb);
    let mut snapshot = empty_snapshot();
    snapshot.mounts = vec![mounted];
    let mut fence = CopyFence::default();
    fence.observe(&snapshot);
    snapshot.mounts.clear();
    snapshot.revision += 1;
    fence.observe(&snapshot);
    assert!(fence.rejects(&Request::Copy {
        from: PathBuf::from("/mapped/selected/old-folder"),
        into: PathBuf::from("/local")
    }));
    assert!(fence.rejects(&Request::CopyMany {
        from: vec![PathBuf::from("/mapped/selected/file")],
        into: PathBuf::from("/local")
    }));
    assert!(!fence.rejects(&Request::Copy {
        from: PathBuf::from("/sshfs/file"),
        into: PathBuf::from("/local")
    }));
}

#[test]
fn continuation_pages_allow_complete_terminal_results_and_keep_terminal_partial_results() {
    let cursor = wire::ListingCursor {
        handle: gvfs_handle(SERVICE, '3', 1),
        offset: 1,
    };
    for terminal in [
        wire::Completeness::Complete,
        wire::Completeness::Partial { failure: None },
    ] {
        let mut pages = [
            page(
                vec![entry("one")],
                Some(cursor.clone()),
                wire::Completeness::Partial { failure: None },
            ),
            page(vec![entry("two")], None, terminal.clone()),
        ]
        .into_iter();
        let listing = list_with(Path::new("/mapped"), &object(), &|| false, |_| {
            Ok(reply(pages.next().unwrap()))
        })
        .unwrap()
        .unwrap();
        assert_eq!(listing.completeness, terminal);
        assert_eq!(listing.entries.len(), 2);
    }
    let mut gap = cursor;
    gap.offset = 2;
    assert!(
        list_with(Path::new("/mapped"), &object(), &|| false, |_| Ok(reply(
            page(
                vec![entry("one")],
                Some(gap.clone()),
                wire::Completeness::Partial { failure: None }
            )
        )))
        .is_err()
    );
}

#[test]
fn discovery_retry_reports_supervisor_handoff_without_certifying_readiness() {
    let ready = reply(page(Vec::new(), None, wire::Completeness::Complete));
    let mut failed = ready.clone();
    failed.snapshot.readiness = wire::Readiness::Failed {
        failure: wire::Failure::new(wire::FailureKind::MissingPackage, "Missing backend"),
    };
    let mut answers = [Ok(failed), Err("old outbound channel stopped".into())].into_iter();
    let mut calls = Vec::new();
    assert_eq!(
        discover_with(&ready.snapshot.service, |request| {
            calls.push(request.clone());
            answers.next().unwrap()
        })
        .unwrap(),
        Discovery::Restarting
    );
    assert!(matches!(
        calls.as_slice(),
        [wire::Request::Snapshot, wire::Request::Discover]
    ));
    let mut foreign = ready.clone();
    foreign.snapshot.service = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into();
    let mut calls = 0;
    assert_eq!(
        discover_with(&ready.snapshot.service, |_| {
            calls += 1;
            Ok(foreign.clone())
        })
        .unwrap(),
        Discovery::Restarting
    );
    assert_eq!(calls, 1);
    let mut starting = ready.clone();
    starting.snapshot.readiness = wire::Readiness::Starting;
    let mut answers = [ready.clone(), starting].into_iter();
    assert!(matches!(
        discover_with(&ready.snapshot.service, |_| Ok(answers.next().unwrap())).unwrap(),
        Discovery::Replied(wire::Snapshot {
            readiness: wire::Readiness::Starting,
            ..
        })
    ));
}

#[test]
fn a_logical_address_keeps_its_form_and_never_leaves_its_mount() {
    let resolved = |address: &str| {
        super::resolve_address(Path::new(address)).map(|path| path.to_str().unwrap().to_owned())
    };
    for (typed, wanted) in [
        ("remote://s/m/1", "remote://s/m/1"),
        ("remote://s/m/1/DCIM/./a", "remote://s/m/1/DCIM/a"),
        ("remote://s/m/1/DCIM/..", "remote://s/m/1"),
        ("remote://s/m/1/DCIM/../../../..", "remote://s/m/1"),
    ] {
        assert_eq!(resolved(typed).as_deref(), Some(wanted), "{typed}");
    }
    assert_eq!(resolved("/home/me"), None);
}

/// The service's side of one listing: a page for every request, each entry
/// dated by its place in the folder.
fn huge_folder(count: usize, request: &wire::Request) -> wire::Reply {
    let wire::Request::Enumerate { cursor, .. } = request else {
        panic!("wrong request")
    };
    let start = cursor.as_ref().map_or(0, |cursor| cursor.offset as usize);
    let end = (start + wire::PAGE_SIZE).min(count);
    let entries = (start..end)
        .map(|at| wire::Entry {
            modified: (at != 7).then_some(1_600_000_000 + at as i64),
            ..entry(&format!("IMG_{at:06}.jpg"))
        })
        .collect();
    let cursor = (end < count).then(|| wire::ListingCursor {
        handle: gvfs_handle(SERVICE, '3', 1),
        offset: end as u32,
    });
    let completeness = if cursor.is_some() {
        wire::Completeness::Partial { failure: None }
    } else {
        wire::Completeness::Complete
    };
    reply(page(entries, cursor, completeness))
}

#[test]
fn a_folder_of_any_size_lists_with_its_dates() {
    const COUNT: usize = 20_000;
    let listing = list_with(Path::new("/mapped"), &object(), &|| false, |request| {
        Ok(huge_folder(COUNT, request))
    })
    .unwrap()
    .unwrap();
    assert_eq!(listing.completeness, wire::Completeness::Complete);
    assert_eq!(listing.entries.len(), COUNT);
    for (at, entry) in listing.entries.iter().enumerate() {
        let date = (at != 7).then_some(1_600_000_000 + at as i64);
        assert_eq!(entry.modified, date, "{}", entry.name);
    }
}

#[test]
fn leaving_a_huge_folder_stops_asking_for_its_pages() {
    let pages = std::cell::Cell::new(0);
    let listing = list_with(
        Path::new("/mapped"),
        &object(),
        &|| pages.get() == 40,
        |request| {
            pages.set(pages.get() + 1);
            Ok(huge_folder(20_000, request))
        },
    );
    assert_eq!(listing.unwrap(), None);
    assert_eq!(pages.get(), 40);
}
