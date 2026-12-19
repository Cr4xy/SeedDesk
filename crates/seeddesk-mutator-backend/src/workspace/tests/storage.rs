use super::lifecycle_tests::helpers::{
    add_alternative_storage, attach_or_recreate_workspace, created_record_for_plan,
    deferred_created_record, file_inode, growth_projection, sorted_entry_names, write_file,
    AlternativeStorage,
};
use super::paths::require_trusted_worktree_storage_base;
use super::storage::*;
use super::*;
use crate::test_git::{git_head, git_in};
use crate::tests_prelude::*;

const GIB: u64 = 1024 * 1024 * 1024;

#[track_caller]
fn observe_default_and_alt(
    repository: &Path,
    alt: &AlternativeStorage,
    default_obs: (u64, u64),
    alt_obs: (u64, u64),
) -> Vec<WorktreeStorageLocation> {
    worktree_storage_locations_observed(repository, &alt.bases, |path| {
        if path == alt.default_base {
            Ok(default_obs)
        } else if path == alt.storage {
            Ok(alt_obs)
        } else {
            bail!("unexpected capacity target {}", path.display())
        }
    })
    .unwrap()
}

#[track_caller]
fn record_deferred_chat_logs(
    store: &ChatStore,
    storage: &Path,
    chats: &[(u64, &str)],
) -> (Vec<TranscriptRecorder>, Vec<PathBuf>) {
    let mut recorders = Vec::new();
    let mut logs = Vec::new();
    for &(chat, identity) in chats {
        let worktree = storage.join(format!("chat-{chat}-{identity}"));
        recorders.push(
            store
                .create_recorder(&deferred_created_record(identity, chat, worktree, chat))
                .unwrap(),
        );
        logs.push(store.log_path(identity));
    }
    (recorders, logs)
}

#[test]
fn private_payloads_follow_recorded_storage_with_a_separate_common_git_directory() {
    let (temporary, repository) = test_repository();
    let common = temporary.path().join("repository-metadata");
    git_in(
        &repository,
        &[
            "init",
            "--quiet",
            "--separate-git-dir",
            common.to_str().unwrap(),
        ],
    );
    let alternate = temporary.path().join("selected-storage");
    fs::create_dir(&alternate).unwrap();
    let base = prepare_worktree_storage_base(&repository, &alternate).unwrap();
    let storage =
        worktree_storage_path_at_base(&base, repository.file_name().unwrap().to_str().unwrap());
    let workspace = ChatWorkspace::create_with_identity_in_storage(
        &repository,
        92,
        "92929292929292929292929292929292",
        &storage,
    )
    .unwrap();
    assert_eq!(workspace.common_git_directory, common);
    assert_eq!(
        workspace.private_state_directory,
        storage.join(seeddesk_workflow::worktree_storage::artifacts::PRIVATE_DIRECTORY)
    );
    let soak = seeddesk_workflow::worktree_storage::artifacts::ChatStoreKind::Soak;
    let private = workspace.private_store(soak).unwrap();
    write_file(private.join("saved"), b"warm soak record");
    assert!(!common
        .join("seeddesk")
        .join(soak.directory())
        .join(&workspace.identity)
        .exists());
    let attached = attach_or_recreate_workspace(&repository, &workspace).unwrap();
    assert_eq!(attached.private_store(soak).unwrap(), private);
    assert!(private.join("saved").is_file());
}

#[test]
fn chat_worktree_storage_rejects_a_redirected_root() {
    let (temporary, repository) = test_repository();
    let redirected = temporary.path().join("redirected-worktrees");
    fs::create_dir(&redirected).unwrap();
    let storage_root = repository
        .parent()
        .unwrap()
        .join(".seeddesk-mutator-worktrees");
    std::os::unix::fs::symlink(&redirected, &storage_root).unwrap();

    let error = ChatWorkspace::create(&repository, 70).unwrap_err();
    assert!(format!("{error:#}").contains("must be a real directory"));
    assert_eq!(fs::read_dir(&redirected).unwrap().count(), 0);
}

#[test]
fn the_space_warning_measures_the_directory_a_new_chat_lands_in() {
    let (temporary, repository) = test_repository();
    let canonical = fs::canonicalize(&repository).unwrap();
    let storage = worktree_storage_path(&canonical).unwrap();

    // The sidebar spends most of its life before the first chat of a
    // checkout exists. Measuring the base answers which filesystem would
    // hold the missing storage without creating it as a side effect.
    assert!(!storage.exists());
    available_workspace_bytes(&repository).unwrap();
    assert!(!storage.exists());

    // Creating that directory does not move it. What the first chat
    // brings into being is the directory the warning was already
    // measuring, so the answer cannot change the moment a chat is made.
    let created = worktree_storage_directory(&canonical).unwrap();
    assert_eq!(created, storage);
    assert_eq!(
        storage.parent().unwrap().file_name().unwrap(),
        WORKTREE_STORAGE_ROOT_NAME
    );
    available_workspace_bytes(&repository).unwrap();

    // The window passes the unresolved checkout path while chat creation canonicalizes first;
    // measuring the unresolved path would inspect the wrong filesystem when a checkout is accessed
    // via symlink.
    let linked = temporary.path().join("linked-checkout");
    std::os::unix::fs::symlink(&canonical, &linked).unwrap();
    assert_eq!(
        worktree_storage_path(&fs::canonicalize(&linked).unwrap()).unwrap(),
        storage
    );
    available_workspace_bytes(&linked).unwrap();
}

#[test]
fn an_unmarked_default_is_unavailable_until_empty_storage_is_initialized() {
    let (_temporary, repository) = test_repository();
    let canonical = fs::canonicalize(&repository).unwrap();
    let storage = worktree_storage_path(&canonical).unwrap();
    fs::create_dir_all(&storage).unwrap();

    let locations = worktree_storage_locations_observed(&repository, &[], |_| {
        panic!("an unmarked storage directory must not be measured")
    })
    .unwrap();
    assert_eq!(locations.len(), 1);
    assert_eq!(locations[0].available_bytes, None);
    assert!(locations[0]
        .unavailable_reason
        .as_deref()
        .is_some_and(|reason| reason.contains(".seeddesk-storage-v1")));

    assert_eq!(worktree_storage_directory(&repository).unwrap(), storage);
    let (_, common_git_directory) = resolve_canonical_repository(&repository).unwrap();
    seeddesk_workflow::worktree_storage::validate_mutator_worktree_storage_marker(
        &storage,
        &common_git_directory,
    )
    .unwrap();
}

#[test]
fn worktree_placement_prefers_the_usable_location_with_the_most_space() {
    let (temporary, repository) = test_repository();
    let alt = add_alternative_storage(&repository, temporary.path(), "external-volume");

    let locations = observe_default_and_alt(&repository, &alt, (100, 1), (250, 2));
    assert_eq!(locations.len(), 2);
    assert!(locations[0].is_default);
    assert_eq!(
        best_worktree_storage_location(&locations).unwrap().storage,
        alt.storage
    );

    let mut device = 0;
    let tied = worktree_storage_locations_observed(&repository, &alt.bases, |_| {
        device += 1;
        Ok((100, device))
    })
    .unwrap();
    assert!(
        best_worktree_storage_location(&tied).unwrap().is_default,
        "equal readings retain the default-first settings order"
    );

    let unavailable = temporary.path().join("disconnected-volume");
    fs::rename(&alt.base, &unavailable).unwrap();
    let after_disconnect =
        worktree_storage_locations_observed(&repository, &alt.bases, |_| Ok((100, 1))).unwrap();
    assert_eq!(after_disconnect[1].available_bytes, None);
    assert!(after_disconnect[1].unavailable_reason.is_some());
    assert!(
        best_worktree_storage_location(&after_disconnect)
            .unwrap()
            .is_default
    );
}

#[test]
fn a_twenty_chat_burst_spreads_and_old_allowances_stop_biasing_placement() {
    use seeddesk_workflow::worktree_storage::placement;
    let (temporary, repository) = test_repository();
    let alt = add_alternative_storage(&repository, temporary.path(), "burst-volume");
    let mut next_device = 10;
    let mut locations = worktree_storage_locations_observed(&repository, &alt.bases, |_| {
        next_device += 1;
        Ok((
            if next_device == 11 {
                300 * GIB
            } else {
                360 * GIB
            },
            next_device,
        ))
    })
    .unwrap();
    let mut projections = Vec::new();
    let mut counts = [0, 0];
    for _ in 0..20 {
        apply_worktree_growth_reservations(&mut locations, projections.clone());
        let selected = best_worktree_storage_location(&locations).unwrap();
        counts[if selected.is_default { 0 } else { 1 }] += 1;
        projections.push(growth_projection(
            &selected.storage,
            selected.filesystem_device,
            placement::allowance_at(1000, 1000),
        ));
    }
    assert!(
        counts[0] > 0 && counts[1] > 0,
        "the burst was placed {counts:?}"
    );
    for projection in &mut projections {
        projection.growth_bytes =
            placement::allowance_at(1000, 1000 + placement::ALLOWANCE_LIFETIME_MS);
    }
    apply_worktree_growth_reservations(&mut locations, projections);
    assert!(
        !best_worktree_storage_location(&locations)
            .unwrap()
            .is_default
    );
    // A physical low-space warning outranks even a large forecast elsewhere.
    locations[0].available_bytes = Some(132 * GIB);
    locations[0].projected_available_bytes = Some(i128::from(132 * GIB));
    locations[1].available_bytes = Some(556 * GIB);
    locations[1].projected_available_bytes = Some(-i128::from(100 * GIB));
    assert!(
        !best_worktree_storage_location(&locations)
            .unwrap()
            .is_default
    );
}

#[test]
fn worktree_placement_reserves_additional_growth_separately_from_actual_sizes() {
    let (temporary, repository) = test_repository();
    let alt = add_alternative_storage(&repository, temporary.path(), "external-volume");
    let mut locations =
        observe_default_and_alt(&repository, &alt, (400 * GIB, 11), (370 * GIB, 22));

    let mut projections = (0..10)
        .map(|_| {
            growth_projection(
                &locations[0].storage,
                Some(11),
                WORKTREE_CHAT_GROWTH_TARGET_BYTES,
            )
        })
        .collect::<Vec<_>>();
    projections.push(growth_projection(
        &locations[1].storage,
        Some(22),
        WORKTREE_CHAT_GROWTH_TARGET_BYTES,
    ));
    apply_worktree_growth_reservations(&mut locations, projections);

    assert_eq!(locations[0].growth_reservation_bytes, 200 * GIB);
    assert_eq!(
        locations[0].projected_available_bytes,
        Some(i128::from(200 * GIB))
    );
    assert_eq!(locations[1].growth_reservation_bytes, 20 * GIB);
    assert_eq!(
        locations[1].projected_available_bytes,
        Some(i128::from(350 * GIB))
    );
    assert_eq!(
        best_worktree_storage_location(&locations).unwrap().storage,
        alt.storage,
        "lower current free space wins when it retains more projected room"
    );
}

#[test]
fn growth_reservations_are_shared_by_locations_on_one_filesystem() {
    let (temporary, repository) = test_repository();
    let alt = add_alternative_storage(&repository, temporary.path(), "same-filesystem-base");
    let mut locations =
        worktree_storage_locations_observed(&repository, &alt.bases, |_| Ok((300 * GIB, 77)))
            .unwrap();
    let projections = [
        growth_projection(
            &locations[0].storage,
            Some(77),
            WORKTREE_CHAT_GROWTH_TARGET_BYTES,
        ),
        growth_projection(
            &locations[1].storage,
            Some(77),
            WORKTREE_CHAT_GROWTH_TARGET_BYTES,
        ),
    ];
    apply_worktree_growth_reservations(&mut locations, projections);

    assert_eq!(locations[0].growth_reservation_bytes, 40 * GIB);
    assert_eq!(locations[1].growth_reservation_bytes, 40 * GIB);
    assert_eq!(
        locations[0].projected_available_bytes,
        Some(i128::from(260 * GIB))
    );
    assert_eq!(
        locations[1].projected_available_bytes,
        Some(i128::from(260 * GIB))
    );
    assert!(
        best_worktree_storage_location(&locations)
            .unwrap()
            .is_default,
        "same-filesystem ties retain the existing default-first order"
    );
}

#[test]
fn signed_projection_prefers_the_less_overcommitted_filesystem() {
    let (temporary, repository) = test_repository();
    let alt = add_alternative_storage(&repository, temporary.path(), "overcommitted-volume");
    let mut locations = observe_default_and_alt(&repository, &alt, (50 * GIB, 41), (40 * GIB, 42));
    let default_storage = locations[0].storage.clone();
    let alternative_projection_storage = locations[1].storage.clone();
    let projections = (0..5)
        .map(|_| {
            growth_projection(
                &default_storage,
                Some(41),
                WORKTREE_CHAT_GROWTH_TARGET_BYTES,
            )
        })
        .chain((0..3).map(|_| {
            growth_projection(
                &alternative_projection_storage,
                Some(42),
                WORKTREE_CHAT_GROWTH_TARGET_BYTES,
            )
        }));
    apply_worktree_growth_reservations(&mut locations, projections);

    assert_eq!(
        locations[0].projected_available_bytes,
        Some(-50 * i128::from(GIB))
    );
    assert_eq!(
        locations[1].projected_available_bytes,
        Some(-20 * i128::from(GIB))
    );
    assert_eq!(
        best_worktree_storage_location(&locations).unwrap().storage,
        alt.storage,
        "negative headroom must retain its ordering instead of clamping every deficit to zero"
    );
}

#[test]
fn an_in_flight_chat_stage_and_worktree_make_one_reservation() {
    let (_temporary, repository) = test_repository();
    let store = ChatStore::open(&repository).unwrap();
    let storage = worktree_storage_directory(&repository).unwrap();
    let identity = "33333333333333333333333333333333";
    let worktree = storage.join(format!("chat-3-{identity}"));
    let recorder = store
        .create_staged_recorder(&deferred_created_record(identity, 3, worktree.clone(), 1))
        .unwrap();
    fs::create_dir(&worktree).unwrap();
    let worktree_metadata = fs::metadata(&worktree).unwrap();
    store
        .write_chat_worktree_usage(
            identity,
            &seeddesk_workflow::worktree_storage::artifacts::ChatFilesystemUsage {
                schema: crate::CHAT_SIDECAR_SCHEMA,
                allocated_bytes: 7 * GIB,
                filesystem_device: worktree_metadata.dev(),
                directory_inode: worktree_metadata.ino(),
                directory_ctime: worktree_metadata.ctime(),
                directory_ctime_nsec: worktree_metadata.ctime_nsec(),
                chat_allocated_bytes: None,
                filesystem_allocated_bytes: std::collections::BTreeMap::from([(
                    worktree_metadata.dev(),
                    7 * GIB,
                )]),
            },
        )
        .unwrap();
    let locations = worktree_storage_locations_unreserved(&repository, &[]).unwrap();

    let projections = stored_worktree_growth_projections(&store, &locations).unwrap();
    assert_eq!(projections.len(), 1);
    assert_eq!(projections[0].storage, storage);
    assert_eq!(projections[0].growth_bytes, 20 * GIB);

    drop(recorder);
}

#[test]
fn cleaned_archives_release_growth_reservations_but_deferred_chats_do_not() {
    let (_temporary, repository) = test_repository();
    let store = ChatStore::open(&repository).unwrap();
    let storage = worktree_storage_directory(&repository).unwrap();
    let device = fs::metadata(&storage).unwrap().dev();
    let location = WorktreeStorageLocation {
        base: storage.parent().unwrap().to_path_buf(),
        storage: storage.clone(),
        is_default: true,
        placement_candidate: true,
        filesystem_device: Some(device),
        available_bytes: Some(100),
        growth_reservation_bytes: 0,
        shared_growth_reservation_bytes: 0,
        projected_available_bytes: Some(100),
        unavailable_reason: None,
        unsafe_base: None,
    };
    let header = |identity: &str, chat: u64| ChatLogHeader {
        uuid: identity.to_owned(),
        chat,
        agent: ChatAgent::chosen(AgentModel::CodexSol),
        branch: format!("mutator/{identity}/chat-{chat}"),
        worktree: storage.join(format!("chat-{chat}-{identity}")),
        base_branch: "main".to_owned(),
        base_oid: "0".repeat(40),
        workspace_deferred: true,
        worktrees_on_demand: false,
        created_unix_ms: 1,
        repair: None,
        duplicated_from: None,
        duplicated_messages: None,
        duplicate_request_id: None,
    };
    let deferred = header("11111111111111111111111111111111", 1);
    store
        .write_chat_worktree_usage(
            &deferred.uuid,
            &seeddesk_workflow::worktree_storage::artifacts::ChatFilesystemUsage {
                schema: crate::CHAT_SIDECAR_SCHEMA,
                allocated_bytes: 19 * 1024 * 1024 * 1024,
                filesystem_device: device,
                directory_inode: 1,
                directory_ctime: 2,
                directory_ctime_nsec: 3,
                chat_allocated_bytes: None,
                filesystem_allocated_bytes: std::collections::BTreeMap::new(),
            },
        )
        .unwrap();
    assert_eq!(
        projection_for_chat_header(&store, &deferred, std::slice::from_ref(&location))
            .unwrap()
            .growth_bytes,
        WORKTREE_CHAT_GROWTH_TARGET_BYTES,
        "an unmaterialized chat receives the full reservation even if an old estimate remains"
    );

    let archived = header("22222222222222222222222222222222", 2);
    store.write_chat_archived(&archived.uuid, true).unwrap();
    assert_eq!(
        projection_for_chat_header(&store, &archived, std::slice::from_ref(&location)),
        None,
        "a cleaned archived workspace is no longer expected to grow soon"
    );

    fs::create_dir(&archived.worktree).unwrap();
    assert!(
        projection_for_chat_header(&store, &archived, std::slice::from_ref(&location)).is_none(),
        "archiving releases the speculative allowance even when files remain"
    );
}

#[test]
fn a_chat_stays_on_its_marked_storage_after_the_setting_is_removed() {
    let (temporary, repository) = test_repository();
    let alt = add_alternative_storage(&repository, temporary.path(), "external-volume");
    let identity = "00000000000000000000000000000123";
    let workspace =
        ChatWorkspace::create_with_identity_in_storage(&repository, 123, identity, &alt.storage)
            .unwrap();
    assert_eq!(workspace.path.parent(), Some(alt.storage.as_path()));

    assert!(alt
        .settings
        .remove_worktree_storage_base(&alt.base)
        .unwrap()
        .is_empty());
    let recovered = ChatWorkspace::create_at_with_identity(
        &repository,
        123,
        &workspace.base_oid,
        &workspace.base_branch,
        identity,
    )
    .unwrap();
    assert_eq!(
        recovered.path, workspace.path,
        "an idempotent retry follows Git's existing link before selecting storage again"
    );

    fs::remove_dir_all(&workspace.path).unwrap();
    let recreated_partial = ChatWorkspace::create_at_with_identity(
        &repository,
        123,
        &workspace.base_oid,
        &workspace.base_branch,
        identity,
    )
    .unwrap();
    assert_eq!(
        recreated_partial.path, workspace.path,
        "a missing partially created checkout keeps Git's first recorded location"
    );

    git_in(
        &repository,
        &[
            "worktree",
            "remove",
            "--force",
            workspace.path.to_str().unwrap(),
        ],
    );
    let restored = attach_or_recreate_workspace(&repository, &workspace).unwrap();
    assert_eq!(restored.path.parent(), Some(alt.storage.as_path()));
    assert!(alt
        .settings
        .validated_worktree_storage_bases()
        .unwrap()
        .is_empty());
}

#[test]
fn agent_worktree_catalog_reuses_the_workspace_repository_identity() {
    let temporary = tempfile::tempdir().unwrap();
    let canonical = temporary.path().join("not-a-git-checkout");
    let common_git_directory = canonical.join(".git");
    fs::create_dir_all(&common_git_directory).unwrap();
    let storage = worktree_storage_path(&canonical).unwrap();
    fs::create_dir_all(&storage).unwrap();
    seeddesk_workflow::worktree_storage::initialize_mutator_worktree_storage_marker(
        &storage,
        &common_git_directory,
    )
    .unwrap();
    let (_store_temporary, store) = test_chat_store();
    let (_recorders, logs) = record_deferred_chat_logs(
        &store,
        &storage,
        &[
            (1, "11111111111111111111111111111111"),
            (2, "22222222222222222222222222222222"),
        ],
    );

    let mut resolutions = 0;
    let catalog = agent_worktree_storage_paths_observed(
        &canonical,
        &storage,
        &logs,
        |requested| {
            resolutions += 1;
            assert_eq!(requested, canonical);
            Ok((canonical.clone(), common_git_directory.clone()))
        },
        |base| panic!("the chat's own base {} is already checked", base.display()),
    )
    .unwrap();
    assert_eq!(resolutions, 1);
    assert_eq!(catalog, vec![storage]);
}

#[test]
fn the_workspace_sign_warns_below_two_hundred_gibibytes_and_alarms_below_a_hundred() {
    assert_eq!(WORKSPACE_SPACE_LOW_BYTES, 200 * GIB);
    assert_eq!(WORKSPACE_SPACE_CRITICAL_BYTES, 100 * GIB);

    assert_eq!(WorkspaceSpaceWarning::of(u64::MAX), None);
    assert_eq!(WorkspaceSpaceWarning::of(200 * GIB), None);
    assert_eq!(
        WorkspaceSpaceWarning::of(200 * GIB - 1),
        Some(WorkspaceSpaceWarning::Low)
    );
    assert_eq!(
        WorkspaceSpaceWarning::of(100 * GIB),
        Some(WorkspaceSpaceWarning::Low)
    );
    assert_eq!(
        WorkspaceSpaceWarning::of(100 * GIB - 1),
        Some(WorkspaceSpaceWarning::Critical)
    );
    assert_eq!(
        WorkspaceSpaceWarning::of(0),
        Some(WorkspaceSpaceWarning::Critical)
    );

    assert_ne!(
        WorkspaceSpaceWarning::Low.color(),
        WorkspaceSpaceWarning::Critical.color()
    );
}

#[test]
fn the_agent_chat_projection_carries_archive_and_descent_markers_but_no_other_sidecar() {
    let temporary = tempfile::tempdir().unwrap();
    let shared = temporary.path();
    let directory = shared.join(CHAT_STORE_DIRECTORY_NAME);
    fs::create_dir(&directory).unwrap();

    let working = "00000000000000000000000000000001";
    let retired = "00000000000000000000000000000002";
    let foreign = "00000000000000000000000000000003";
    for identity in [working, retired, foreign] {
        seeddesk_atomic_file::write(directory.join(format!("{identity}{CHAT_LOG_SUFFIX}")), b"")
            .unwrap();
    }
    seeddesk_atomic_file::write(
        directory.join(format!("{retired}{CHAT_ARCHIVED_SUFFIX}")),
        b"",
    )
    .unwrap();
    // A foreign marker reads as unarchived rather than hiding a chat, so it
    // must not fail the launch that builds this projection either.
    std::os::unix::fs::symlink(
        "/dev/null",
        directory.join(format!("{foreign}{CHAT_ARCHIVED_SUFFIX}")),
    )
    .unwrap();
    seeddesk_atomic_file::write(
        directory.join(format!("{retired}{CHAT_SPAWNED_BY_SUFFIX}")),
        working.as_bytes(),
    )
    .unwrap();
    std::os::unix::fs::symlink(
        "/dev/null",
        directory.join(format!("{foreign}{CHAT_SPAWNED_BY_SUFFIX}")),
    )
    .unwrap();
    // Every other sidecar stays out: the store also holds authenticated
    // sockets, and a chat name carries text its reader typed.
    seeddesk_atomic_file::write(directory.join(format!("{working}.name")), b"private").unwrap();
    seeddesk_atomic_file::write(directory.join(format!("{working}.order")), b"3").unwrap();
    seeddesk_atomic_file::write(
        directory.join(format!("{working}.worktrees")),
        b"{\"schema\":1,\"worktrees\":[]}",
    )
    .unwrap();

    let (projected, entries) = agent_chat_log_paths(shared).unwrap();
    assert_eq!(projected, directory);
    let names: Vec<&str> = entries
        .iter()
        .map(|path| path.file_name().unwrap().to_str().unwrap())
        .collect();
    assert!(
        names.contains(&format!("{working}.worktrees").as_str()),
        "{names:?}"
    );

    // A survey that cannot see the marker reads every retired chat as a
    // working one, which is how an archived chat would win the earliest
    // flake claim and own a repair it will never make.
    assert!(
        names.contains(&format!("{retired}{CHAT_ARCHIVED_SUFFIX}").as_str()),
        "{names:?}"
    );
    assert!(
        !names.contains(&format!("{foreign}{CHAT_ARCHIVED_SUFFIX}").as_str()),
        "{names:?}"
    );
    assert!(
        names.contains(&format!("{working}{CHAT_LOG_SUFFIX}").as_str()),
        "{names:?}"
    );
    // A chat asking what the chats it prepared are doing finds them by these
    // markers; without one it could only guess them from its own transcript.
    assert!(
        names.contains(&format!("{retired}{CHAT_SPAWNED_BY_SUFFIX}").as_str()),
        "{names:?}"
    );
    assert!(
        !names.contains(&format!("{foreign}{CHAT_SPAWNED_BY_SUFFIX}").as_str()),
        "{names:?}"
    );
    assert!(
        !names
            .iter()
            .any(|name| name.ends_with(".name") || name.ends_with(".order")),
        "{names:?}"
    );
}

#[test]
fn retained_history_remains_complete_beyond_the_old_file_quota() {
    let temporary = tempfile::tempdir().unwrap();
    let shared = temporary.path();
    let store = shared.join(CHAT_STORE_DIRECTORY_NAME);
    fs::create_dir(&store).unwrap();
    for number in 1..=8192 {
        for suffix in [CHAT_LOG_SUFFIX, CHAT_ARCHIVED_SUFFIX] {
            fs::File::create_new(store.join(format!("{number:032x}{suffix}"))).unwrap();
        }
    }
    let (_, before) = agent_chat_log_paths(shared).unwrap();
    assert_eq!(before.len(), 16_384);
    let extra = store.join(format!("{:032x}{CHAT_LOG_SUFFIX}", 8193));
    seeddesk_atomic_file::write(&extra, b"{}\n").unwrap();
    let (_, after) = agent_chat_log_paths(shared).unwrap();
    assert_eq!(after.len(), 16_385);
    assert!(after.windows(2).all(|pair| pair[0] < pair[1]));
    let view = sync_agent_chat_view(shared, &after).unwrap();
    assert_eq!(fs::read_dir(&view).unwrap().count(), 16_385);
    for path in &after {
        let source = fs::metadata(path).unwrap();
        let linked = fs::metadata(view.join(path.file_name().unwrap())).unwrap();
        assert_eq!((source.dev(), source.ino()), (linked.dev(), linked.ino()));
    }
}

/// The sandbox mounts a single hardlinked view of the store instead of per-file binds, so it must
/// mirror the selected inodes as the store updates while excluding anything unvouched.
#[test]
fn the_agent_chat_view_follows_the_store_by_inode_and_holds_nothing_else() {
    use std::io::Write;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let temporary = tempfile::tempdir().unwrap();
    let shared = temporary.path();
    let store = shared.join(CHAT_STORE_DIRECTORY_NAME);
    fs::create_dir(&store).unwrap();
    let working = "00000000000000000000000000000001";
    let retired = "00000000000000000000000000000002";
    let transcript = store.join(format!("{working}{CHAT_LOG_SUFFIX}"));
    seeddesk_atomic_file::write(&transcript, "{}\n").unwrap();
    let activity = store.join(format!("{working}{CHAT_ACTIVITY_SUFFIX}"));
    seeddesk_atomic_file::write(&activity, "{\"kind\":\"created\"}\n").unwrap();
    let retired_transcript = store.join(format!("{retired}{CHAT_LOG_SUFFIX}"));
    seeddesk_atomic_file::write(&retired_transcript, "").unwrap();
    let marker = store.join(format!("{retired}{CHAT_ARCHIVED_SUFFIX}"));
    seeddesk_atomic_file::write(&marker, "").unwrap();
    seeddesk_atomic_file::write(store.join(format!("{working}.name")), "private").unwrap();
    let _host = std::os::unix::net::UnixListener::bind(store.join("i-1-host.sock")).unwrap();

    let sync = || {
        let (listed, logs) = agent_chat_log_paths(shared).unwrap();
        assert_eq!(listed, store);
        (sync_agent_chat_view(shared, &logs).unwrap(), logs)
    };
    let name = |path: &std::path::Path| path.file_name().unwrap().to_str().unwrap().to_owned();

    let (view, logs) = sync();
    assert_eq!(view, shared.join(AGENT_CHAT_VIEW_DIRECTORY_NAME));
    assert_eq!(
        fs::metadata(&view).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        sorted_entry_names(&view),
        logs.iter().map(|log| name(log)).collect::<Vec<_>>(),
        "the view holds the selection and nothing else: no sidecar, no socket"
    );
    for log in &logs {
        assert_eq!(file_inode(&view.join(name(log))), file_inode(log));
    }

    // The same inode, so an append shows through as it did through a bind.
    fs::OpenOptions::new()
        .append(true)
        .open(&transcript)
        .unwrap()
        .write_all(b"{\"more\":1}\n")
        .unwrap();
    assert_eq!(
        fs::read_to_string(view.join(name(&transcript))).unwrap(),
        "{}\n{\"more\":1}\n"
    );

    let linked = file_inode(&view.join(name(&transcript)));
    sync();
    assert_eq!(file_inode(&view.join(name(&transcript))), linked);
    assert_eq!(fs::metadata(&transcript).unwrap().nlink(), 2);

    let replacement = store.join("replacement.tmp");
    write_file(&replacement, "{\"kind\":\"replaced\"}\n");
    fs::rename(&replacement, &activity).unwrap();
    fs::remove_file(&marker).unwrap();
    write_file(view.join("stray"), "");
    fs::create_dir(view.join(format!("{working}{CHAT_ARCHIVED_SUFFIX}"))).unwrap();
    sync();
    assert_eq!(
        file_inode(&view.join(name(&activity))),
        file_inode(&activity)
    );
    let mut expected = vec![
        name(&transcript),
        name(&activity),
        name(&retired_transcript),
    ];
    expected.sort();
    assert_eq!(sorted_entry_names(&view), expected);

    // A launch that listed the store before a chat was created leaves that
    // chat linked when a concurrent launch already linked the very file the
    // store holds, and removes it only once the store no longer does.
    let (_, earlier_listing) = sync();
    let late = store.join(format!("00000000000000000000000000000003{CHAT_LOG_SUFFIX}"));
    write_file(&late, "");
    sync();
    sync_agent_chat_view(shared, &earlier_listing).unwrap();
    assert_eq!(file_inode(&view.join(name(&late))), file_inode(&late));
    fs::remove_file(&late).unwrap();
    sync_agent_chat_view(shared, &earlier_listing).unwrap();
    assert!(!view.join(name(&late)).exists());
}

/// Retained gate logs are linked into the agent view from the broker's directory (never the store)
/// upon creation, preserved across launches, and removed once the broker retires them.
#[test]
fn the_agent_chat_view_carries_each_retained_gate_log_beside_the_transcripts() {
    let temporary = tempfile::tempdir().unwrap();
    let shared = temporary.path();
    let store = shared.join(CHAT_STORE_DIRECTORY_NAME);
    fs::create_dir(&store).unwrap();
    let chat = "00000000000000000000000000000001";
    write_file(store.join(format!("{chat}{CHAT_LOG_SUFFIX}")), "{}\n");
    // Only the broker's directory holds gate logs; a name of that shape in
    // the store is some other file and stays out.
    let planted = store.join(gate_log_name(chat, &format!("{:032x}", 9)));
    write_file(&planted, "not the broker's");
    let commit = "a".repeat(40);
    let open = |attempt: &str| {
        GateOutputLog::create(
            shared,
            &GateLogHeader {
                flake_gate: false,
                chat,
                attempt,
                commit: &commit,
                expected_repositories: &[],
                preview: Some(&PreviewScope::Bundle),
                worktree: Path::new("/worktrees/chat-1"),
                started_unix_ms: 1,
            },
            None,
        )
        .unwrap()
    };
    let view = shared.join(AGENT_CHAT_VIEW_DIRECTORY_NAME);

    let attempt = format!("{:032x}", 1);
    let log = open(&attempt);
    let name = gate_log_name(chat, &attempt);
    let source = shared.join(GATE_LOG_DIRECTORY_NAME).join(&name);
    assert_eq!(log.agent_path(), store.join(&name));
    // Linked as the broker creates it, before any launch refreshed the view,
    // so a chat parked on this gate can already read it.
    assert_eq!(file_inode(&view.join(&name)), file_inode(&source));
    log.append(GateLogStream::Stdout, b"visible while the gate runs\n");
    assert!(fs::read_to_string(view.join(&name))
        .unwrap()
        .contains("visible while the gate runs"));

    let (listed, logs) = agent_chat_log_paths(shared).unwrap();
    assert_eq!(listed, store);
    assert!(logs.contains(&source), "{logs:?}");
    assert!(!logs.contains(&planted), "{logs:?}");
    sync_agent_chat_view(shared, &logs).unwrap();
    assert_eq!(file_inode(&view.join(&name)), file_inode(&source));
    assert!(!view.join(planted.file_name().unwrap()).exists());

    // A launch that listed its sources before a gate began keeps the link
    // that gate's broker made in the meantime.
    let (_, earlier) = agent_chat_log_paths(shared).unwrap();
    let later = gate_log_name(chat, &format!("{:032x}", 2));
    drop(open(&format!("{:032x}", 2)));
    sync_agent_chat_view(shared, &earlier).unwrap();
    assert_eq!(
        file_inode(&view.join(&later)),
        file_inode(&shared.join(GATE_LOG_DIRECTORY_NAME).join(&later))
    );

    let retired = fs::symlink_metadata(&source).unwrap();
    fs::remove_file(&source).unwrap();
    withdraw_gate_log_from_agent_view(shared, OsStr::new(&name), &retired).unwrap();
    assert!(!view.join(&name).exists());
    fs::remove_file(shared.join(GATE_LOG_DIRECTORY_NAME).join(&later)).unwrap();
    let (_, logs) = agent_chat_log_paths(shared).unwrap();
    sync_agent_chat_view(shared, &logs).unwrap();
    assert!(!view.join(&later).exists());
}

#[test]
fn measuring_free_space_and_reopening_the_store_fence_nothing_in_a_steady_state() {
    let (_temporary, repository) = test_repository();
    let store = ChatStore::open(&repository).unwrap();
    let storage = worktree_storage_directory(&repository).unwrap();
    let common = store.shared_state_directory.parent().unwrap().to_path_buf();
    let canonical = fs::canonicalize(&repository).unwrap();
    let identity = "34343434343434343434343434343434";
    drop(
        store
            .create_recorder(&deferred_created_record(
                identity,
                4,
                storage.join(format!("chat-4-{identity}")),
                1,
            ))
            .unwrap(),
    );
    worktree_storage_locations_unreserved(&repository, &[]).unwrap();

    let before = crate::directory_syncs_on_this_thread();
    for _ in 0..8 {
        worktree_storage_locations_unreserved(&repository, &[]).unwrap();
        ChatStore::open(&repository).unwrap();
    }
    assert_eq!(
        crate::directory_syncs_on_this_thread(),
        before,
        "a free-space check and a store open that change nothing must not flush the drive"
    );
    assert!(
        !store
            .shared_state_directory
            .join(crate::CHAT_ATTACHMENT_DIRECTORY_NAME)
            .exists(),
        "neither measuring space nor opening the store creates the attachment store"
    );

    assert_eq!(
        recorded_chat_worktree_storages(&canonical, &common).unwrap(),
        vec![storage.clone()]
    );
    let log = store.log_path(identity);
    seeddesk_atomic_file::write(&log, b"").unwrap();
    assert_eq!(
        recorded_chat_worktree_storages(&canonical, &common).unwrap(),
        vec![storage]
    );
    fs::remove_file(&log).unwrap();
    assert!(recorded_chat_worktree_storages(&canonical, &common)
        .unwrap()
        .is_empty());
}

#[test]
fn archive_and_restore_reach_an_existing_agent_view_without_another_launch() {
    let (_temporary, store) = test_chat_store();
    let identity = "72727272727272727272727272727272";
    let (_, logs) = agent_chat_log_paths(&store.shared_state_directory).unwrap();
    let view = sync_agent_chat_view(&store.shared_state_directory, &logs).unwrap();
    let marker = view.join(format!("{identity}{CHAT_ARCHIVED_SUFFIX}"));
    assert!(!marker.exists());
    store.write_chat_archived(identity, true).unwrap();
    assert!(marker.exists());
    let source = fs::metadata(store.archived_path(identity)).unwrap();
    let linked = fs::metadata(&marker).unwrap();
    assert_eq!((linked.dev(), linked.ino()), (source.dev(), source.ino()));
    store.write_chat_archived(identity, false).unwrap();
    assert!(!marker.exists());
    store.write_chat_archived(identity, true).unwrap();
    assert!(marker.exists());
    assert!(
        publish_chat_archive_to_agent_view(&store.shared_state_directory, "../invalid").is_err()
    );
}

#[test]
fn deferred_reservation_survives_publication_between_the_two_transcript_scans() {
    let (temporary, repository) = test_repository();
    let _clock = seeddesk_core::clock::harness::HarnessClock::install(temporary.path());
    let store = ChatStore::open(&repository).unwrap();
    let identity = "abababababababababababababababab";
    let (planned, claim) =
        ChatWorkspace::plan_with_identity_reserved(&repository, 101, identity, &store).unwrap();
    let recorder = store
        .create_reserved_chat_recorder(&created_record_for_plan(identity, 101, &planned, true, 1))
        .unwrap();
    drop(claim);
    let stage = recorder.path.clone();
    let locations = worktree_storage_locations_unreserved(&repository, &[]).unwrap();
    let mut published = None;
    let projections = stored_worktree_growth_projections_observed(&store, &locations, || {
        published = Some(store.publish_staged_recorder(identity, recorder).unwrap());
        assert!(!stage.exists());
        assert!(!planned.path.exists());
    })
    .unwrap();
    assert_eq!(
        projections.len(),
        1,
        "publication cannot hide or duplicate a reservation"
    );
    assert_eq!(
        projections[0].growth_bytes,
        WORKTREE_CHAT_GROWTH_TARGET_BYTES
    );
    assert_eq!(
        stored_worktree_growth_projections(&store, &locations)
            .unwrap()
            .len(),
        1
    );
    store
        .write_chat_done(
            identity,
            Some(&crate::ChatDone::by_agent(2, false, &"a".repeat(40))),
        )
        .unwrap();
    assert_eq!(
        stored_worktree_growth_projections(&store, &locations).unwrap()[0].growth_bytes,
        0
    );
    store.clear_chat_done(identity).unwrap();
    let reopened = ChatStore::open(&repository).unwrap();
    assert_eq!(
        stored_worktree_growth_projections(&reopened, &locations).unwrap()[0].growth_bytes,
        WORKTREE_CHAT_GROWTH_TARGET_BYTES
    );
}

#[test]
fn abandoned_writers_retire_under_placement_claim_but_ready_stages_keep_one_reservation() {
    use seeddesk_workflow::worktree_storage::placement;
    let (temporary, repository) = test_repository();
    let _clock = seeddesk_core::clock::harness::HarnessClock::install(temporary.path());
    // Disable contention seeding so startup does not hand the janitor cursor to a background
    // cleanup worker.
    let store = seeddesk_core::lock_diagnostics::contention::with_seed(None, || {
        ChatStore::open(&repository).unwrap()
    });
    let (_, common) = resolve_canonical_repository(&repository).unwrap();
    let locations = worktree_storage_locations_unreserved(&repository, &[]).unwrap();
    for (number, ready) in [(103, false), (104, true)] {
        let identity = format!("{number:032x}");
        let (planned, claim) =
            ChatWorkspace::plan_with_identity_reserved(&repository, number, &identity, &store)
                .unwrap();
        let mut header = test_created_record(&identity, number);
        if let TranscriptRecord::Created {
            worktree,
            workspace_deferred,
            worktrees_on_demand,
            ..
        } = &mut header
        {
            *worktree = planned.path;
            *workspace_deferred = true;
            *worktrees_on_demand = true;
        }
        let recorder = store.create_reserved_chat_recorder(&header).unwrap();
        drop(claim);
        let mut stage = recorder.path.clone();
        if ready {
            recorder.file.sync_all().unwrap();
            let committed = stage.with_extension("ready");
            fs::rename(&stage, &committed).unwrap();
            stage = committed;
        }
        drop(recorder);
        let deadline = test_deadline(Duration::from_secs(3));
        if !ready {
            let claim = store.lock_worktree_placement().unwrap();
            store.inject_deferred_stage_yield();
            loop {
                let pass = store.cleanup_abandoned_chat_stages().unwrap();
                if pass.deferred_retirement {
                    break;
                }
                assert!(!seeddesk_test_seal::hang_guard::passed(deadline));
                assert!(seeddesk_wait::lock_free(&stage, &|| {
                    seeddesk_test_seal::hang_guard::remaining(deadline)
                },)
                .unwrap());
                if pass.janitor_busy {
                    assert!(store.await_chat_stage_janitor().unwrap());
                }
            }
            assert!(stage.exists(), "retirement must wait for placement");
            assert!(placement::get(&common, &identity).unwrap().is_some());
            // The forced boundary left the cursor past the deferred entry.
            // Ending that cursor still owes a fresh sweep to retire it.
            loop {
                let end = store.cleanup_abandoned_chat_stages().unwrap();
                if !end.janitor_busy {
                    assert!(end.more_possible);
                    assert_eq!(end.removed, 0);
                    break;
                }
                assert!(!seeddesk_test_seal::hang_guard::passed(deadline));
                assert!(store.await_chat_stage_janitor().unwrap());
            }
            drop(claim);
        }
        store.finish_chat_stage_removal(&stage, deadline).unwrap();
        assert!(!stage.exists());
        assert_eq!(store.log_path(&identity).exists(), ready);
        assert_eq!(placement::get(&common, &identity).unwrap().is_some(), ready);
        assert_eq!(
            stored_worktree_growth_projections(&store, &locations)
                .unwrap()
                .len(),
            usize::from(ready),
            "recovery must neither lose nor double a reservation"
        );
    }
}

#[test]
fn a_new_external_deferred_chat_reserves_only_its_destination_and_abandoned_creation_releases_it() {
    use seeddesk_workflow::worktree_storage::placement;
    let (temporary, repository) = test_repository();
    let _clock = seeddesk_core::clock::harness::HarnessClock::install(temporary.path());
    let alternative = temporary.path().join("external");
    fs::create_dir(&alternative).unwrap();
    let base = prepare_worktree_storage_base(&repository, &alternative).unwrap();
    let storage =
        worktree_storage_path_at_base(&base, repository.file_name().unwrap().to_str().unwrap());
    let store = ChatStore::open(&repository).unwrap();
    let (_, common) = resolve_canonical_repository(&repository).unwrap();
    let identity = "acacacacacacacacacacacacacacacac";
    let worktree = storage.join(format!("chat-102-{identity}"));
    let stage = ".stage-v2-fixture.incomplete";
    placement::reserve(&common, identity, &worktree, Some(stage)).unwrap();
    let mut locations =
        worktree_storage_locations_observed(&repository, &[base], |_| Ok((1000, 11))).unwrap();
    // The observation device is synthetic; projection still names exactly one
    // destination, with no fallback root beside Git even before host startup.
    let projections = stored_worktree_growth_projections(&store, &locations).unwrap();
    assert_eq!(projections.len(), 1);
    assert_eq!(projections[0].storage, storage);
    apply_worktree_growth_reservations(&mut locations, projections);
    assert_eq!(
        locations[1].growth_reservation_bytes,
        WORKTREE_CHAT_GROWTH_TARGET_BYTES
    );
    fs::rename(&storage, storage.with_extension("disconnected")).unwrap();
    assert_eq!(
        placement::inventory(&common).unwrap().len(),
        1,
        "a disconnected retained location does not prevent surveying usable candidates"
    );
    placement::cancel_stage(&common, identity, stage).unwrap();
    assert!(stored_worktree_growth_projections(&store, &locations)
        .unwrap()
        .is_empty());
}

#[test]
fn a_serial_fleet_accounts_for_each_deferred_chat_before_choosing_the_next_location() {
    let (temporary, repository) = test_repository();
    let alternative = temporary.path().join("fleet-storage");
    fs::create_dir(&alternative).unwrap();
    let base = prepare_worktree_storage_base(&repository, &alternative).unwrap();
    let bases = vec![base];
    // Inject independent filesystem observations: no real second drive or
    // concurrent process schedule is needed to exercise fleet selection.
    let actual_device = fs::metadata(&repository).unwrap().dev();
    let mut reads = 0;
    let locations = worktree_storage_locations_observed(&repository, &bases, |_| {
        reads += 1;
        Ok((
            if reads == 1 { 500 * GIB } else { 510 * GIB },
            if reads == 1 {
                actual_device.wrapping_add(1)
            } else {
                actual_device.wrapping_add(2)
            },
        ))
    })
    .unwrap();
    let store = ChatStore::open(&repository).unwrap();
    let head = git_head(&repository);
    let mut counts = [0; 2];
    for number in 1..=16 {
        let mut forecast = locations.clone();
        let projections = stored_worktree_growth_projections(&store, &forecast).unwrap();
        apply_worktree_growth_reservations(&mut forecast, projections);
        let selected = best_worktree_storage_location(&forecast).unwrap();
        counts[usize::from(!selected.is_default)] += 1;
        let identity = format!("{number:032x}");
        let plan = ChatWorkspace::plan_at_with_identity_in_storage(
            &repository,
            number,
            &head,
            "main",
            &identity,
            &selected.storage,
        )
        .unwrap();
        let recorder = store
            .create_reserved_chat_recorder(&created_record_for_plan(
                &identity, number, &plan, true, number,
            ))
            .unwrap();
        store.publish_staged_recorder(&identity, recorder).unwrap();
    }
    assert_eq!(
        counts,
        [8, 8],
        "both candidates must lose headroom as their own deferred fleet grows"
    );
}

/// Resolving a canonical checkout reads `.git` directly without starting Git,
/// and sees a replaced `.git` immediately.
#[test]
fn a_canonical_checkout_is_resolved_with_git_once_until_it_is_replaced() {
    let (temporary, repository) = test_repository();
    let processes = || {
        let before = crate::SANDBOX_SPAWNS_ON_THIS_THREAD.get();
        let resolved = resolve_canonical_repository(&repository).unwrap();
        (
            resolved,
            crate::SANDBOX_SPAWNS_ON_THIS_THREAD.get() - before,
        )
    };
    let (first, asked) = processes();
    assert_eq!(asked, 0, "no Git process is started");
    for _ in 0..3 {
        assert_eq!(processes(), (first.clone(), 0));
    }

    let replaced = temporary.path().join("replaced-git");
    fs::rename(repository.join(".git"), &replaced).unwrap();
    seeddesk_atomic_file::write(
        repository.join(".git"),
        format!("gitdir: {}\n", replaced.display()),
    )
    .unwrap();
    let (second, asked) = processes();
    assert_eq!(asked, 0, "replacing .git still starts no Git process");
    assert_eq!(second.1, fs::canonicalize(&replaced).unwrap());
    assert_ne!(second.1, first.1);
    assert_eq!(processes().1, 0);
}

#[test]
fn private_provider_state_directory_is_restricted_to_owner_only_under_permissive_umask() {
    const TEST: &str =
        "workspace::storage_tests::private_provider_state_directory_is_restricted_to_owner_only_under_permissive_umask";
    const MASK: &str = "SEEDDESK_TEST_PRIVATE_PROVIDER_STATE_DIR_UMASK";
    let Ok(mask) = std::env::var(MASK) else {
        // umask is process-wide: exercise permissive umask 0022 alone in a child.
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", TEST])
            .env(MASK, "022")
            .output()
            .unwrap();
        let report = String::from_utf8_lossy(&child.stdout);
        let stderr = String::from_utf8_lossy(&child.stderr);
        assert!(
            child.status.success() && report.contains("1 passed"),
            "umask 022 child failed:\nstdout:\n{report}\nstderr:\n{stderr}"
        );
        return;
    };
    // SAFETY: umask only replaces this child process's creation mask.
    unsafe { libc::umask(u32::from_str_radix(&mask, 8).unwrap()) };

    let (temporary, repository) = test_repository();
    let (_, common) = resolve_canonical_repository(&repository).unwrap();

    let private_root = ensure_private_provider_state_directory(&common).unwrap();
    assert_eq!(private_root, common.join("seeddesk/mutator-provider-state"));
    assert_eq!(
        fs::symlink_metadata(&private_root).unwrap().mode() & 0o7777,
        0o700,
        "fresh mutator-provider-state directory must be 0700 even under umask 0022"
    );

    fs::set_permissions(&private_root, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        fs::symlink_metadata(&private_root).unwrap().mode() & 0o7777,
        0o755
    );
    let tightened = ensure_private_provider_state_directory(&common).unwrap();
    assert_eq!(tightened, private_root);
    assert_eq!(
        fs::symlink_metadata(&tightened).unwrap().mode() & 0o7777,
        0o700,
        "pre-existing permissive mutator-provider-state directory must be tightened to 0700"
    );

    fs::remove_dir(&private_root).unwrap();
    let redirected = temporary.path().join("redirected-provider-state");
    fs::create_dir(&redirected).unwrap();
    std::os::unix::fs::symlink(&redirected, &private_root).unwrap();
    let error = ensure_private_provider_state_directory(&common).unwrap_err();
    assert!(
        format!("{error:#}").contains("must be a real directory"),
        "{error:#}"
    );
}

#[test]
fn a_storage_base_others_could_write_to_is_refused_unless_sticky() {
    let (temporary, repository) = test_repository();
    let open = temporary.path().join("open-storage");
    fs::create_dir(&open).unwrap();
    fs::set_permissions(&open, fs::Permissions::from_mode(0o777)).unwrap();
    let error = format!(
        "{:#}",
        prepare_worktree_storage_base(&repository, &open).unwrap_err()
    );
    assert!(
        error.contains("everyone can write to it") && error.contains("Settings, Worktree storage"),
        "{error}"
    );

    // Sticky, nobody but a file's owner may replace it, so a group may write.
    let sticky = temporary.path().join("sticky-storage");
    fs::create_dir(&sticky).unwrap();
    fs::set_permissions(&sticky, fs::Permissions::from_mode(0o1775)).unwrap();
    prepare_worktree_storage_base(&repository, &sticky).unwrap();
}

#[test]
fn an_agent_sees_no_sibling_chats_kept_below_a_base_others_can_write_to() {
    let (temporary, repository) = test_repository();
    let alt = add_alternative_storage(&repository, temporary.path(), "shared-volume");
    let (canonical, common_git_directory) = resolve_canonical_repository(&repository).unwrap();
    let own = worktree_storage_directory(&repository).unwrap();
    let (_store_temporary, store) = test_chat_store();
    let (recorders, logs) = record_deferred_chat_logs(
        &store,
        &alt.storage,
        &[
            (1, "11111111111111111111111111111111"),
            (2, "22222222222222222222222222222222"),
        ],
    );
    drop(recorders);
    let catalog = || {
        let mut checked = Vec::new();
        let storages = agent_worktree_storage_paths_observed(
            &canonical,
            &own,
            &logs,
            |_| Ok((canonical.clone(), common_git_directory.clone())),
            |base| {
                checked.push(base.to_path_buf());
                require_trusted_worktree_storage_base(base)
            },
        )
        .unwrap();
        (storages, checked)
    };

    fs::set_permissions(&alt.base, fs::Permissions::from_mode(0o777)).unwrap();
    let (storages, checked) = catalog();
    assert_eq!(storages, std::slice::from_ref(&own));
    assert_eq!(
        checked,
        std::slice::from_ref(&alt.base),
        "one check, however many chats"
    );

    fs::set_permissions(&alt.base, fs::Permissions::from_mode(0o755)).unwrap();
    let (storages, _) = catalog();
    assert_eq!(storages.len(), 2);
    assert!(storages.contains(&own) && storages.contains(&alt.storage));
}

#[test]
fn a_location_whose_base_others_can_write_to_says_why_it_is_unavailable() {
    use seeddesk_core::storage_base::BasePermissionProblem;
    let (temporary, repository) = test_repository();
    let alt = add_alternative_storage(&repository, temporary.path(), "shared-volume");
    fs::set_permissions(&alt.base, fs::Permissions::from_mode(0o777)).unwrap();
    let locations =
        worktree_storage_locations_observed(&repository, &alt.bases, |_| Ok((100, 1))).unwrap();
    assert_eq!(locations[0].unsafe_base, None);
    assert_eq!(
        locations[1].unsafe_base,
        Some(BasePermissionProblem::EveryoneCanWrite)
    );
    assert!(locations[1]
        .unavailable_reason
        .as_deref()
        .is_some_and(|reason| reason.contains("is not safe to use: everyone can write to it")));
}
