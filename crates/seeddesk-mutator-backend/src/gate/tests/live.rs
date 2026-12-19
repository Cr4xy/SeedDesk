use super::*;

#[track_caller]
fn add_chat_worktree(repository: &Path, branch: &str, path: &Path, at: &str) {
    run_git(
        repository,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            branch,
            path.to_str().unwrap(),
            at,
        ],
    );
}

fn landing_work_location(
    identity: &str,
    branch: &str,
    worktree: Option<PathBuf>,
    landing: &str,
) -> ChatWorkLocation {
    ChatWorkLocation {
        app_landing_matches: true,
        identity: identity.to_owned(),
        branch: branch.to_owned(),
        worktree,
        claim: ActiveClaim::Landing(landing.to_owned()),
    }
}

#[test]
fn only_a_real_performance_record_is_offered_to_a_chat() {
    let root = tempfile::tempdir().unwrap();
    let record = root.path().join("performance");
    assert_eq!(performance_record_binding(&record), None);
    fs::create_dir(&record).unwrap();
    assert_eq!(performance_record_binding(&record), Some(record.as_path()));

    let file = root.path().join("file");
    seeddesk_atomic_file::write(&file, b"").unwrap();
    assert_eq!(performance_record_binding(&file), None);
    let link = root.path().join("link");
    std::os::unix::fs::symlink(&record, &link).unwrap();
    assert_eq!(performance_record_binding(&link), None);
}

#[test]
fn broker_build_identities_expose_their_leading_commit() {
    let oid = "0123456789abcdef0123456789abcdef01234567";
    assert_eq!(build_id_commit(oid), Some(oid));
    assert_eq!(build_id_commit(&format!("{oid}-dirty")), Some(oid));
    assert_eq!(build_id_commit(&format!("{oid}-fault")), Some(oid));
    assert_eq!(build_id_commit("development"), None);
    assert_eq!(build_id_commit(""), None);
    assert_eq!(
        build_id_commit("0123456789ABCDEF0123456789abcdef01234567"),
        None,
        "uppercase identities are not canonical Git OIDs"
    );
}

#[test]
fn broker_identity_response_requires_the_current_wire_shape() {
    let identity = serde_json::json!({
        "status": "identity",
        "version": GENERATION_CONTROL_VERSION,
        "build_id": "1".repeat(40),
    });
    assert_eq!(
        parse_broker_identity_response(identity.to_string().as_bytes()).unwrap(),
        "1".repeat(40)
    );
    let rejected = serde_json::json!({
        "status": "rejected",
        "version": GENERATION_CONTROL_VERSION,
        "reason": "invalid generation control request: unknown variant `broker_identity`",
    });
    for invalid in [
        rejected,
        serde_json::json!({
            "status": "identity",
            "version": 1,
            "build_id": "1".repeat(40),
        }),
        serde_json::json!({
            "status": "identity",
            "version": GENERATION_CONTROL_VERSION,
            "build_id": "",
        }),
        serde_json::json!({
            "status": "identity",
            "version": GENERATION_CONTROL_VERSION,
            "build_id": "1".repeat(40),
            "unexpected": true,
        }),
        serde_json::json!({
            "status": "confirmed",
            "version": GENERATION_CONTROL_VERSION,
        }),
    ] {
        assert!(parse_broker_identity_response(invalid.to_string().as_bytes()).is_err());
    }
}

/// Window reads running generation ID from broker's performance record (the only unprivileged
/// source), ignores extra fields, and rejects records without a live session.
#[test]
fn the_running_generation_is_read_from_a_fresh_record_of_the_live_broker() {
    let temporary = tempfile::tempdir().unwrap();
    let directory = temporary.path().join("performance");
    fs::create_dir(&directory).unwrap();
    let snapshot = directory.join(PERFORMANCE_SNAPSHOT_NAME);

    assert!(
        read_performance_record_identity(&directory)
            .unwrap()
            .is_none(),
        "a session that has not measured a minute yet has written no record"
    );

    seeddesk_atomic_file::write(
        &snapshot,
        serde_json::json!({
            "schema": 2,
            "sequence": 8,
            "run_id": "0d90e17c-ac02-4fd7-a791-ce25be6e1414",
            "broker_build_id": "b".repeat(40),
            "generation_build_id": format!("{}-dirty", "a".repeat(40)),
            "generation_candidate_id": "c".repeat(64),
            "captured_unix_seconds": 1_000_000,
            "phases": {"loop_dispatch": {"count": 3}},
        })
        .to_string(),
    )
    .unwrap();
    let identity = read_performance_record_identity(&directory)
        .unwrap()
        .expect("a written record is read");
    assert_eq!(identity.broker_build_id, "b".repeat(40));
    assert_eq!(identity.captured_unix_seconds, 1_000_000);
    assert_eq!(
        build_id_commit(&identity.generation_build_id),
        Some("a".repeat(40).as_str()),
        "a generation built from a dirty tree still names the commit it stands on"
    );

    seeddesk_atomic_file::write(&snapshot, "{\"schema\":2}").unwrap();
    assert!(
        read_performance_record_identity(&directory).is_err(),
        "a record that exists and does not carry the identity is a fault"
    );

    // No live broker answers here, so the running generation is unknown
    // however fresh the record looks. That is the direction this must
    // fail in: an unknown generation runs nothing.
    seeddesk_atomic_file::write(
        &snapshot,
        serde_json::json!({
            "broker_build_id": "b".repeat(40),
            "generation_build_id": "a".repeat(40),
            "captured_unix_seconds": 1_000_000,
        })
        .to_string(),
    )
    .unwrap();
    assert_eq!(
        running_generation_commit(&directory, 1_000_000)
            .ok()
            .flatten(),
        None
    );
    assert_eq!(
        running_generation_commit(
            &directory,
            1_000_000 + MAX_PERFORMANCE_SNAPSHOT_AGE_SECONDS + 1,
        )
        .unwrap(),
        None,
        "a record too old to speak for the session is not consulted at all"
    );
}

/// Landed work is running exactly when the generation's own commit
/// contains it, and a comparison that cannot be made costs one badge
/// rather than every badge.
#[test]
fn the_running_generation_contains_the_landings_it_was_built_from() {
    let (_temporary, repository) = test_repository();
    let base = git_head(&repository);
    let later = commit_repo_file(
        &repository,
        "docs/NOTE.md",
        "landed later\n",
        "later landing",
    );

    let performance = repository.join("no-performance-record");
    let unknown = calculate_active_generation(
        &repository,
        &performance,
        BTreeSet::from([base.clone()]),
        &[],
        &ActiveGenerationRetained::default(),
        1_000_000,
    )
    .unwrap();
    assert_eq!(
        unknown.contained,
        BTreeSet::new(),
        "with no generation to speak for, nothing this chat landed is running"
    );
    assert_eq!(
        unknown.unmoved,
        BTreeSet::new(),
        "and no chat can be holding exactly what a session nobody vouches for runs"
    );
    assert_eq!(unknown.retained, ActiveGenerationRetained::default());

    let answers = |generation: &str, merged: BTreeSet<String>| {
        active_generation_answers(
            &repository,
            generation,
            &merged,
            &[],
            &ActiveGenerationRetained::default(),
        )
    };
    let early = answers(
        &base,
        BTreeSet::from([base.clone(), later.clone(), "f".repeat(40)]),
    );
    assert_eq!(
        early.contained,
        BTreeSet::from([base.clone()]),
        "the generation runs what it was built from and nothing after it"
    );
    assert_eq!(
        early.retained.ancestry,
        Some((
            base.clone(),
            BTreeMap::from([(base.clone(), true), (later.clone(), false)])
        )),
        "a commit the repository does not hold cannot be compared, so it is asked \
         about again next pass rather than remembered as an answer"
    );
    assert_eq!(
        answers(&later, BTreeSet::from([base.clone(), later.clone()])).contained,
        BTreeSet::from([base, later]),
        "a later generation still runs every landing it was built on top of"
    );
}

/// Whether a chat holds anything the running generation does not is asked of
/// its own worktree, in reads that must not disturb the agent working there,
/// and an answer that cannot be had is not an answer of no.
#[test]
fn a_chat_is_compared_against_the_generation_by_its_own_head_and_worktree() {
    let (temporary, repository) = test_repository();
    let generation = git_head(&repository);
    let worktree = temporary.path().join("chat-worktree");
    add_chat_worktree(&repository, "mutator/live/chat-1", &worktree, &generation);
    // A branch whose linked checkout has been reclaimed, and a chat whose
    // branch is gone as well.
    run_git(&repository, &["branch", "mutator/live/chat-2", &generation]);
    let chats = [
        landing_work_location(
            "chat-1",
            "mutator/live/chat-1",
            Some(worktree.clone()),
            &generation,
        ),
        landing_work_location("chat-2", "mutator/live/chat-2", None, &generation),
        landing_work_location("chat-3", "mutator/live/chat-3", None, &generation),
    ];

    let comparison = chats_without_work_beyond_generation(&repository, &generation, &chats, None);
    assert_eq!(
        comparison.unmoved,
        BTreeSet::from(["chat-1".to_owned(), "chat-2".to_owned()]),
        "a reclaimed workspace has no working files left to hold anything, so its \
         branch alone says what the chat has; a branch that is gone says nothing"
    );
    assert_eq!(
        comparison.ancestry,
        BTreeMap::from([(generation.clone(), true)]),
        "both chats stand on the one commit, which is walked once and kept"
    );

    let mut unverified_apps = chats.clone();
    unverified_apps[0].app_landing_matches = false;
    assert!(!chats_without_work_beyond_generation(
        &repository,
        &generation,
        &unverified_apps,
        None
    )
    .unmoved
    .contains("chat-1"));

    // The retained answer is what a later pass uses, so an unchanged head
    // never pays for the same walk twice.
    let cached = chats_without_work_beyond_generation(
        &repository,
        &generation,
        &chats,
        Some(&BTreeMap::from([(generation.clone(), false)])),
    );
    assert_eq!(
        cached.unmoved,
        BTreeSet::new(),
        "ancestry between two existing commits cannot change, so it is not asked again"
    );

    // Rewriting identical content makes git's index stat-dirty; read-only checks must not rewrite
    // it.
    let tracked = worktree.join("src/lib.rs");
    let contents = fs::read(&tracked).unwrap();
    seeddesk_atomic_file::write(&tracked, &contents).unwrap();
    let index = repository.join(".git/worktrees/chat-worktree/index");
    let before = fs::metadata(&index).unwrap().modified().unwrap();
    assert_eq!(
        worktree_head_and_modification(&repository.join(".git"), &worktree).unwrap(),
        (generation.clone(), false),
        "a worktree standing on its commit with nothing changed around it"
    );
    assert_eq!(
        fs::metadata(&index).unwrap().modified().unwrap(),
        before,
        "the read holds no lock and writes no index in a worktree it does not own"
    );

    seeddesk_atomic_file::write(worktree.join("uncommitted"), "work in progress\n").unwrap();
    assert_eq!(
        worktree_head_and_modification(&repository.join(".git"), &worktree).unwrap(),
        (generation.clone(), true),
        "a file the chat has not committed is work its own HEAD does not have"
    );
    assert_eq!(
        chats_without_work_beyond_generation(&repository, &generation, &chats[..1], None).unmoved,
        BTreeSet::new(),
        "and it costs the row its Active badge without any walk of the history"
    );

    fs::remove_dir_all(&worktree).unwrap();
    assert!(
        worktree_head_and_modification(&repository.join(".git"), &worktree).is_err(),
        "a worktree that is not there is unanswerable rather than unmodified"
    );

    let (head, modified) = parse_worktree_status(&format!(
        "# branch.oid {generation}\0# branch.head mutator/live/chat-1\0? scratch\0"
    ))
    .unwrap();
    assert_eq!((head.as_str(), modified), (generation.as_str(), true));
    assert!(
        parse_worktree_status("# branch.oid (initial)\0# branch.head main\0").is_err(),
        "a branch with no commit on it names no work to compare"
    );
}

/// Polled every few seconds for all landed chats (~1,700 Git processes per pass without caching).
/// Caches across passes unless a branch, worktree, landing, or generation changes, and skips rows
/// that cannot say Active.
#[test]
fn a_probe_pass_reads_only_what_could_have_changed_since_the_last() {
    let (temporary, repository) = test_repository();
    let commit = |name: &str| commit_repo_file(&repository, name, name, name);
    // Twelve landings whose chats were reclaimed, more than are ever asked
    // about one at a time.
    let landings = (1..=12)
        .map(|landing| commit(&format!("landing-{landing}")))
        .collect::<Vec<_>>();
    let mut chats = landings
        .iter()
        .enumerate()
        .map(|(index, landing)| {
            let branch = format!("mutator/reclaimed-{index}/chat-1");
            run_git(&repository, &["branch", &branch, landing]);
            landing_work_location(&format!("reclaimed-{index}"), &branch, None, landing)
        })
        .collect::<Vec<_>>();
    let generation = landings.last().unwrap().clone();
    let mut worktree = |name: &str, at: &str| {
        let path = temporary.path().join(name);
        let branch = format!("mutator/{name}/chat-1");
        add_chat_worktree(&repository, &branch, &path, at);
        chats.push(landing_work_location(name, &branch, Some(path.clone()), at));
        path
    };
    let open = worktree("open", &generation);
    let unloaded_landing = commit("landing-13");
    worktree("unloaded", &unloaded_landing);
    let merged = landings
        .iter()
        .cloned()
        .chain([unloaded_landing.clone()])
        .collect::<BTreeSet<_>>();
    let pass = |generation: &str, retained: &ActiveGenerationRetained| {
        let before = crate::SANDBOX_SPAWNS_ON_THIS_THREAD.get();
        let answers = active_generation_answers(&repository, generation, &merged, &chats, retained);
        let spawned = crate::SANDBOX_SPAWNS_ON_THIS_THREAD.get() - before;
        (answers, spawned)
    };
    let named = |names: &[&str]| {
        names
            .iter()
            .map(|name| (*name).to_owned())
            .collect::<BTreeSet<_>>()
    };
    let reclaimed = |count: usize| {
        (0..count)
            .map(|index| format!("reclaimed-{index}"))
            .collect::<BTreeSet<_>>()
    };

    let (cold, spawned) = pass(&generation, &ActiveGenerationRetained::default());
    assert_eq!(
        cold.contained,
        landings.iter().cloned().collect::<BTreeSet<_>>()
    );
    let mut running = reclaimed(12);
    running.extend(named(&["open"]));
    assert_eq!(cold.unmoved, running);
    assert_eq!(
        spawned, 3,
        "a first pass walks the generation's history once for all thirteen landings, \
         lists the branches once for every reclaimed chat, and reads the one worktree \
         whose row can say Active"
    );

    let (warm, spawned) = pass(&generation, &cold.retained);
    assert_eq!(warm.unmoved, running);
    assert_eq!(
        spawned, 2,
        "an unchanged pass asks nothing it already knows: one listing of the branches \
         and one look at the open worktree, and never the worktree of a landing the \
         desktop does not run"
    );

    seeddesk_atomic_file::write(open.join("uncommitted"), "work in progress\n").unwrap();
    let (edited, spawned) = pass(&generation, &warm.retained);
    assert_eq!(
        edited.unmoved,
        reclaimed(12),
        "an edit nobody has committed still takes Active off, however much is retained"
    );
    assert_eq!(spawned, 2);
    fs::remove_file(open.join("uncommitted")).unwrap();

    let (reloaded, spawned) = pass(&unloaded_landing, &edited.retained);
    assert_eq!(reloaded.contained, merged);
    let mut running = reclaimed(12);
    running.extend(named(&["open", "unloaded"]));
    assert_eq!(reloaded.unmoved, running);
    assert_eq!(
        spawned, 5,
        "a generation built on the last keeps every yes: one question whether it was \
         built on it, one about the landing it now runs, the branch listing, and the \
         two worktrees that can say Active now"
    );

    // A preview of an older revision is not built on what ran before it,
    // so nothing carries over, and only what it was built from can say
    // Active.
    let older = landings[5].clone();
    let (previewed, spawned) = pass(&older, &reloaded.retained);
    assert_eq!(
        previewed.contained,
        landings[..6].iter().cloned().collect::<BTreeSet<_>>()
    );
    assert_eq!(previewed.unmoved, reclaimed(6));
    assert_eq!(
        spawned, 3,
        "the question whether it was built on the last, one walk of its history, and \
         the branch listing; no worktree holds a landing it runs"
    );
}

#[test]
fn restart_probe_classifies_stable_drift_between_broker_and_canonical() {
    let (_temporary, repository) = test_repository();
    let broker_oid = git_head(&repository);
    let generation_oid = commit_repo_file(
        &repository,
        "docs/NOTE.md",
        "generation-only documentation\n",
        "generation change",
    );
    assert_eq!(
        stable_paths_between(&repository, &broker_oid, &generation_oid).unwrap(),
        Vec::<String>::new(),
        "generation-only drift never demands a broker restart"
    );

    let stable_oid = commit_repo_file(
        &repository,
        "src/compositor.rs",
        "// newer broker\n",
        "stable change",
    );
    assert_eq!(
        stable_paths_between(&repository, &broker_oid, &stable_oid).unwrap(),
        vec!["src/compositor.rs".to_owned()]
    );
    assert_eq!(
        stable_paths_between(&repository, &stable_oid, &stable_oid).unwrap(),
        Vec::<String>::new(),
        "a broker rebuilt from the exact canonical HEAD clears the warning"
    );
}

/// The restart control asks about a kept build the way the restart worker
/// will find it. A receipt this window cannot read, in a format a newer build
/// wrote, must not hide a build that worker can install.
#[test]
fn restart_probe_finds_a_kept_build_whatever_its_receipt_says() {
    let (_temporary, repository) = test_repository();
    let common = repository.join(".git");
    let head = git_head(&repository);
    assert_eq!(
        canonical_restart_readiness(&repository, &common, &head),
        Some(RestartReadiness::Missing)
    );

    let kept = seeddesk_core::canonical_build::kept_build_directory(&common, &head).unwrap();
    fs::create_dir_all(&kept).unwrap();
    for directory in [kept.parent().unwrap(), kept.as_path()] {
        fs::set_permissions(directory, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let receipt = kept.join(seeddesk_core::canonical_build::CANONICAL_BUILD_RECEIPT_NAME);
    write_file_with_mode(
        &receipt,
        format!("seeddesk-canonical-build-proof-v99\nhead {head}\n"),
        0o400,
    );
    write_file_with_mode(&kept.join("seeddeskctl"), "controller", 0o500);
    let unreadable = seeddesk_core::canonical_build::CanonicalBuildProof::open(&common, &head)
        .expect_err("this version cannot read the receipt a newer one wrote");
    assert!(
        format!("{unreadable:#}").contains("unsupported format"),
        "{unreadable:#}"
    );

    assert_eq!(
        canonical_restart_readiness(&repository, &common, &head),
        Some(RestartReadiness::Kept)
    );
}
