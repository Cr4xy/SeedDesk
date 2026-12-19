use super::*;

#[track_caller]
fn commit_symlink(repository: &Path, path: &str, target: &str, message: &str) -> String {
    let full = repository.join(path);
    fs::remove_file(&full).unwrap();
    std::os::unix::fs::symlink(target, &full).unwrap();
    commit_all(repository, message)
}

/// Gate, VM harness, and account Makefile changes are previewable because they execute nothing a
/// preview leaves standing. Root Makefile (or shadowing GNUmakefile/makefile) is classified
/// separately as sudo input since root's make reads it before entering root/.
#[test]
fn a_range_that_changes_only_the_gate_is_previewable() {
    let (repository, _) = initialize_repository();
    // Today's layout: the physical boundary marker makes `root/` the
    // privileged sources, so this is the classification real commits get.
    commit_path(
        repository.path(),
        "root/Cargo.toml",
        "[workspace]\n",
        "add the root workspace",
    );
    let base_oid = commit_path(
        repository.path(),
        "root/boundary-v1.json",
        "{\"version\":1}\n",
        "mark the physical root boundary",
    );
    for (path, body) in [
        ("scripts/check.sh", "# gate\n"),
        ("scripts/cargo.sh", "# trusted cargo\n"),
        ("tests/vm/vm_test.py", "# harness\n"),
        ("scripts/account.mk", "check:\n"),
    ] {
        let candidate = commit_path(repository.path(), path, body, "change the gate");
        assert_eq!(
            classify_range_class(repository.path(), &base_oid, &candidate, "gate proposal")
                .unwrap(),
            Eligibility::Eligible(RangeClass::GenerationOnly),
            "{path} is compiled into nothing that keeps running"
        );
    }

    let candidate = commit_path(
        repository.path(),
        "Makefile",
        "run-fast:\n\t@:\n",
        "change the sudo entry",
    );
    assert_eq!(
        classify_range_class(
            repository.path(),
            &base_oid,
            &candidate,
            "root entry proposal"
        )
        .unwrap(),
        Eligibility::Eligible(RangeClass::GenerationOnly)
    );
    use seeddesk_workflow::preview_closure::{root_code_changes_for_range, RootCodeChanges};
    assert_eq!(
        root_code_changes_for_range(
            repository.path(),
            &base_oid,
            &candidate,
            &["Makefile".to_owned()],
        ),
        RootCodeChanges::Known {
            paths: vec!["Makefile".to_owned()],
        }
    );
    for shadow in ["GNUmakefile", "makefile"] {
        let shadowing = commit_path(
            repository.path(),
            shadow,
            "run-fast:\n\t@:\n",
            "shadow the sudo entry",
        );
        assert_eq!(
            root_code_changes_for_range(
                repository.path(),
                &candidate,
                &shadowing,
                &[shadow.to_owned()],
            ),
            RootCodeChanges::Known {
                paths: vec![shadow.to_owned()],
            },
            "root's make reads {shadow} before Makefile"
        );
        git_success(
            repository.path(),
            ["rm", "--quiet", shadow],
            "remove shadow",
        )
        .unwrap();
        commit_all(repository.path(), "remove the shadow");
    }
    let account = commit_path(
        repository.path(),
        "scripts/account.mk",
        "check:\n\t@false\n",
        "change an account goal",
    );
    assert_eq!(
        root_code_changes_for_range(
            repository.path(),
            &candidate,
            &account,
            &["scripts/account.mk".to_owned()],
        ),
        RootCodeChanges::Known { paths: Vec::new() },
        "root's make never reads the account goals"
    );
}

/// A module the crate declares and nothing standing reaches belongs to the
/// applications a preview carries, and stops being previewable the moment
/// the broker reaches it — with no list to keep in step.
#[test]
fn a_module_becomes_unpreviewable_when_the_broker_reaches_it() {
    let (repository, base_oid) = initialize_repository();
    let application_oid = commit_path(
        repository.path(),
        "src/notepad.rs",
        "// edited\n",
        "change an application module",
    );
    assert_eq!(
        classify_range_class(
            repository.path(),
            &base_oid,
            &application_oid,
            "application proposal"
        )
        .unwrap(),
        Eligibility::Eligible(RangeClass::GenerationOnly)
    );

    let reached_oid = commit_path(
        repository.path(),
        "src/compositor.rs",
        "pub fn run() { crate::notepad::edit() }\n",
        "reach it from the broker",
    );
    assert_eq!(
        classify_range_class(
            repository.path(),
            &base_oid,
            &reached_oid,
            "broker proposal"
        )
        .unwrap(),
        Eligibility::Eligible(RangeClass::StableBoundary {
            stable_paths: vec!["src/compositor.rs".to_owned(), "src/notepad.rs".to_owned(),],
        })
    );
}

/// Automatic repair must classify gate changes for independent model-trust review even though
/// previews can carry them: a repair could weaken the harness judging later proposals and its own
/// scratch-worktree validation.
#[test]
fn repair_path_classification_finds_the_gate_that_judges_it() {
    let (repository, base_oid) = initialize_repository();
    for path in [
        "scripts/check.sh",
        "scripts/test-all.sh",
        "tests/vm/vm_test.py",
    ] {
        let changed = vec![path.to_owned()];
        let decision =
            repair_paths_requiring_a_decision(repository.path(), &base_oid, &base_oid, &changed)
                .unwrap();
        assert_eq!(
            decision,
            RepairDecisionPaths {
                source_refusal: None,
                broker_paths: Vec::new(),
                acceptance_paths: changed,
            },
            "{path} must be classified for a model-trust decision"
        );
        assert!(
            decision.requires_explicit_decision(true),
            "stable-proposal authority must not authorize rewriting {path}"
        );
        assert!(!decision.result_allows_broker(false));
        assert!(
            decision.result_allows_broker(true),
            "a source proposal's existing stable authority remains independent"
        );
    }
    for path in ["docs/NOTE.md", "src/notepad.rs", "Makefile", ".gitignore"] {
        assert!(
            repair_paths_requiring_a_decision(
                repository.path(),
                &base_oid,
                &base_oid,
                &[path.to_owned()]
            )
            .unwrap()
                == RepairDecisionPaths::default(),
            "{path} is neither standing source nor the gate"
        );
    }

    let repaired_oid = commit_path(
        repository.path(),
        "src/compositor.rs",
        "pub fn repaired() {}\n",
        "broker repair",
    );
    let broker = vec!["src/compositor.rs".to_owned()];
    let broker_decision =
        repair_paths_requiring_a_decision(repository.path(), &base_oid, &repaired_oid, &broker)
            .unwrap();
    assert_eq!(
        broker_decision,
        RepairDecisionPaths {
            source_refusal: None,
            broker_paths: broker,
            acceptance_paths: Vec::new(),
        },
        "broker source must be classified for a model-trust decision"
    );
    assert!(broker_decision.requires_explicit_decision(false));
    assert!(!broker_decision.requires_explicit_decision(true));
    assert!(broker_decision.result_allows_broker(false));

    let mut legacy_phase = ManagerPhase::AwaitingUnexpectedRepairDecision {
        operation_id: "legacy-repair".to_owned(),
        before_oid: "a".repeat(40),
        repaired_oid: "b".repeat(40),
        diff_sha256: "c".repeat(64),
        broker_paths: vec!["tests/vm/vm_test.py".to_owned()],
        acceptance_paths: Vec::new(),
        patch_path: PathBuf::from("/state/repair.patch"),
        validation_output_path: None,
    };
    normalize_loaded_repair_decision_phase(&mut legacy_phase);
    assert!(matches!(
        legacy_phase,
        ManagerPhase::AwaitingUnexpectedRepairDecision {
            broker_paths,
            acceptance_paths,
            ..
        } if broker_paths.is_empty() && acceptance_paths == ["tests/vm/vm_test.py"]
    ));
}

/// Automatic repair classification must use both pre-repair and candidate endpoint closures; using
/// only the pre-repair closure would report only the caller and omit a module newly reachable in
/// the repair.
#[test]
fn an_unexpected_repair_uses_both_endpoint_closures() {
    let (repository, base_oid) = initialize_repository();
    seeddesk_atomic_file::write(
        repository.path().join("src/notepad.rs"),
        "pub fn edit() { /* repaired */ }\n",
    )
    .unwrap();
    let repaired_oid = commit_path(
        repository.path(),
        "src/compositor.rs",
        "pub fn run() { crate::notepad::edit() }\n",
        "reach a module from the broker",
    );

    assert_eq!(
        repair_paths_requiring_a_decision(
            repository.path(),
            &base_oid,
            &repaired_oid,
            &["src/compositor.rs".to_owned(), "src/notepad.rs".to_owned(),],
        )
        .unwrap(),
        RepairDecisionPaths {
            source_refusal: None,
            broker_paths: vec!["src/compositor.rs".to_owned(), "src/notepad.rs".to_owned(),],
            acceptance_paths: Vec::new(),
        },
    );
}

/// The overlaid cache namespaces and generated bytecode are refused before
/// anything is asked about the running session.
#[test]
fn generation_classifier_excludes_ignored_generated_namespaces() {
    for path in [
        "tests/vm/cache/input",
        "tests/vm/artifacts/run/result",
        "tests/__pycache__/case.pyc",
        "docs/generated.pyc",
    ] {
        assert!(
            forbidden_proposal_input(path),
            "{path} must require manual integration"
        );
    }
    for path in ["tests/vm/vm_test.py", "docs/HOT_RELOAD.md", "src/lib.rs"] {
        assert!(
            !forbidden_proposal_input(path),
            "{path} is a proposal input"
        );
    }
}

#[test]
fn generation_classifier_rejects_broker_changes_from_git_range() {
    let (repository, base_oid) = initialize_repository();
    let broker_oid = commit_path(
        repository.path(),
        "src/compositor.rs",
        "// stable broker change\n",
        "change broker",
    );
    let check = |from: &str, to: &str, label: &str, allow_stable: bool| {
        require_range_within_class(repository.path(), from, to, label, allow_stable)
    };
    let error = check(&base_oid, &broker_oid, "test proposal", false).unwrap_err();
    assert!(format!("{error:#}").contains("src/compositor.rs"));
    // The identical stable range is eligible for a stable-boundary
    // proposal, whose classification is recorded at submission.
    check(&base_oid, &broker_oid, "stable proposal", true).unwrap();
    assert_eq!(
        classify_range_class(repository.path(), &base_oid, &broker_oid, "stable proposal").unwrap(),
        Eligibility::Eligible(RangeClass::StableBoundary {
            stable_paths: vec!["src/compositor.rs".to_owned()],
        })
    );

    let docs_oid = commit_path(
        repository.path(),
        "docs/NOTE.md",
        "generation documentation\n",
        "document generation",
    );
    check(&broker_oid, &docs_oid, "documentation-only proposal", false).unwrap();

    // The ignore policy is compiled into nothing that keeps running, so a
    // preview of a change to it is accurate and one is offered.
    let ignore_oid = commit_path(
        repository.path(),
        ".gitignore",
        "unexpected.bin\n",
        "change the ignore policy",
    );
    check(&docs_oid, &ignore_oid, "ignore-policy proposal", false).unwrap();

    let cache_oid = commit_path(
        repository.path(),
        "tests/vm/cache/README.md",
        "must never be proposal input\n",
        "track cache poison",
    );
    let error = check(&ignore_oid, &cache_oid, "tracked cache proposal", false).unwrap_err();
    assert!(format!("{error:#}").contains("tests/vm/cache/README.md"));
    // The overlaid cache namespace is not stable broker code; it can
    // never be a proposal input, whatever the proposal's class.
    let error = check(&ignore_oid, &cache_oid, "tracked cache proposal", true).unwrap_err();
    assert!(format!("{error:#}").contains("can never be proposal inputs"));

    let symlink_oid = commit_symlink(
        repository.path(),
        "crates/seeddesk-desktop/src/main.rs",
        "/tmp/canonical",
        "symlink poison",
    );
    let error = check(&cache_oid, &symlink_oid, "symlink proposal", false).unwrap_err();
    assert!(format!("{error:#}").contains("non-regular"));
    assert!(format!("{error:#}").contains("120000"));
    // Mode violations are class-independent: a stable-boundary proposal
    // must not smuggle symlinks either.
    let error = check(&cache_oid, &symlink_oid, "symlink proposal", true).unwrap_err();
    assert!(format!("{error:#}").contains("non-regular"));
}

#[test]
fn generation_classifier_cannot_hide_broker_change_as_a_rename() {
    let (repository, _base_oid) = initialize_repository();
    let broker_oid = commit_path(
        repository.path(),
        "src/compositor.rs",
        "// stable broker, rewritten\n",
        "change the broker",
    );
    fs::create_dir_all(repository.path().join("docs")).unwrap();
    git_success(
        repository.path(),
        ["mv", "src/compositor.rs", "docs/disguised.md"],
        "rename stable file into generation path",
    )
    .unwrap();
    let renamed_oid = commit_all(repository.path(), "disguise stable rename");
    let error = require_range_within_class(
        repository.path(),
        &broker_oid,
        &renamed_oid,
        "rename disguise",
        false,
    )
    .unwrap_err();
    assert!(format!("{error:#}").contains("src/compositor.rs"));
}

#[test]
fn repair_classifier_rejects_generation_path_symlink() {
    let (repository, base_oid) = initialize_repository();
    let repaired_oid = commit_symlink(
        repository.path(),
        "crates/seeddesk-desktop/src/main.rs",
        "/tmp/canonical",
        "symlink repair",
    );
    let Eligibility::Ineligible(reason) = classify_chat_range(
        repository.path(),
        &base_oid,
        &repaired_oid,
        "symlink repair",
    )
    .unwrap() else {
        panic!("a symlink was eligible");
    };
    assert!(reason.contains("non-regular"));
    assert!(reason.contains("120000"));
}

#[test]
fn raw_classifier_rejects_gitlink_mode() {
    let raw = b":100644 160000 0000000 1111111 M\0docs/nested\0";
    let error = parse_raw_diff_paths(raw, "gitlink proposal").unwrap_err();
    assert!(format!("{error:#}").contains("160000"));
}

#[test]
fn cleanliness_check_includes_untracked_files() {
    let (repository, _base_oid) = initialize_repository();
    assert!(worktree_is_clean(repository.path()).unwrap());
    seeddesk_atomic_file::write(repository.path().join("untracked.txt"), "not committed\n")
        .unwrap();
    assert!(!worktree_is_clean(repository.path()).unwrap());
    assert!(require_worktree_clean(repository.path(), "test worktree").is_err());
}

/// Only modified, staged, or untracked files make a checkout dirty; ignored files (such as tool
/// state like `.claude/scheduled_tasks.lock`) are never inputs regardless of path or name.
#[test]
fn cleanliness_ignores_every_ignored_file_but_not_untracked_ones() {
    let (repository, _base_oid) = initialize_repository();
    commit_path(
        repository.path(),
        ".gitignore",
        "/.claude/scheduled_tasks.lock\n*.local\n/private/\n",
        "test ignore policy",
    );

    fs::create_dir_all(repository.path().join(".claude")).unwrap();
    seeddesk_atomic_file::write(repository.path().join(".claude/scheduled_tasks.lock"), "")
        .unwrap();
    seeddesk_atomic_file::write(repository.path().join("notes.local"), "ignored notes\n").unwrap();
    fs::create_dir_all(repository.path().join("private/nested")).unwrap();
    seeddesk_atomic_file::write(
        repository.path().join("private/nested/source.rs"),
        "fn ignored() {}\n",
    )
    .unwrap();
    assert!(worktree_is_clean(repository.path()).unwrap());
    require_worktree_clean(repository.path(), "test worktree").unwrap();
    let observation = inspect_canonical(repository.path()).unwrap();
    assert!(observation.clean);
    assert_eq!(observation.dirty_detail, None);

    seeddesk_atomic_file::write(repository.path().join("untracked.txt"), "not committed\n")
        .unwrap();
    assert!(!worktree_is_clean(repository.path()).unwrap());
    let error = require_worktree_clean(repository.path(), "test worktree").unwrap_err();
    assert!(format!("{error:#}").contains("untracked"));
    let observation = inspect_canonical(repository.path()).unwrap();
    assert!(!observation.clean);
    assert_eq!(
        observation.dirty_detail.as_deref(),
        Some("tracked, staged, or untracked files are present")
    );
}

#[track_caller]
fn merge_other_chat_integration(
    repository: &Path,
    base_oid: &str,
    path: &str,
    contents: &str,
) -> String {
    git_success(
        repository,
        ["checkout", "--quiet", "-b", "elsewhere", base_oid],
        "start somebody else's line",
    )
    .unwrap();
    commit_path(repository, path, contents, "another chat's approved work");
    git_success(
        repository,
        [
            "update-ref",
            seeddesk_workflow::chat_range::INTEGRATION_REFERENCE,
            "HEAD",
        ],
        "publish independently approved integration",
    )
    .unwrap();
    git_success(
        repository,
        ["checkout", "--quiet", "-"],
        "return to the chat's line",
    )
    .unwrap();
    merge_no_ff(repository, "elsewhere", "merge integration")
}

/// Chats are not charged for work merged from canonical or integration (already classified, gated,
/// and approved where written); the manager must match the chat window's range calculation or
/// good-faith submissions fail for others' broker changes.
#[test]
fn a_chats_own_range_is_what_its_line_added_to_what_it_merged_in() {
    let (repository, base_oid) = initialize_repository();
    let chat_oid = commit_path(
        repository.path(),
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"this chat\"); }\n",
        "the chat's own work",
    );
    let merged_oid = merge_other_chat_integration(
        repository.path(),
        &base_oid,
        "src/compositor.rs",
        "pub fn run() { /* somebody else's broker change */ }\n",
    );
    assert_ne!(merged_oid, chat_oid);

    assert_eq!(
        classify_chat_range_class(
            repository.path(),
            &base_oid,
            &merged_oid,
            "submitted proposal"
        )
        .unwrap(),
        Eligibility::Eligible(RangeClass::GenerationOnly)
    );
    // The combined candidate is the opposite case: those merged proposals are
    // what it is, so nothing is subtracted from it.
    assert_eq!(
        classify_range_class(
            repository.path(),
            &base_oid,
            &merged_oid,
            "combined integration candidate"
        )
        .unwrap(),
        Eligibility::Eligible(RangeClass::StableBoundary {
            stable_paths: vec!["src/compositor.rs".to_owned()],
        })
    );
}

/// The subtraction reaches the Markdown-only answer as well, which is what
/// changes preview and runtime handover; the exact candidate is still gated.
#[test]
fn a_chats_markdown_only_line_stays_markdown_only_after_a_merge() {
    let (repository, base_oid) = initialize_repository();
    commit_path(
        repository.path(),
        "docs/NOTES.md",
        "what this chat did\n",
        "the chat's own documentation",
    );
    let merged_oid = merge_other_chat_integration(
        repository.path(),
        &base_oid,
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"another chat\"); }\n",
    );

    assert_eq!(
        classify_chat_range_class(
            repository.path(),
            &base_oid,
            &merged_oid,
            "submitted proposal"
        )
        .unwrap(),
        Eligibility::Eligible(RangeClass::DocumentationOnly)
    );
}

#[test]
fn unlanded_imports_and_markdown_cleanup_keep_the_full_proposal_class() {
    for (path, stable) in [
        ("tools/import.py", false),
        ("apps/example/src/main.rs", false),
        ("src/compositor.rs", true),
    ] {
        let (repository, base) = initialize_repository();
        git_success(
            repository.path(),
            ["checkout", "-q", "-b", "external"],
            "CLI branch",
        )
        .unwrap();
        let imported = commit_path(repository.path(), path, "// imported work\n", "CLI change");
        git_success(
            repository.path(),
            ["checkout", "-q", "-b", "chat", &base],
            "chat branch",
        )
        .unwrap();
        merge_no_ff(repository.path(), "external", "import");
        git_success(
            repository.path(),
            ["branch", "-D", "external"],
            "delete CLI source",
        )
        .unwrap();
        for cleanup in [false, true] {
            if cleanup {
                commit_path(repository.path(), "docs/cleanup.md", "cleanup\n", "cleanup");
            }
            let head = head_oid(repository.path());
            let Eligibility::Eligible(range) =
                classify_chat_range(repository.path(), &base, &head, "imported proposal").unwrap()
            else {
                panic!("eligible import");
            };
            let mut paths = vec![path.to_owned()];
            if cleanup {
                paths.push("docs/cleanup.md".to_owned());
            }
            paths.sort();
            assert_eq!(range.changed_paths, paths);
            assert_eq!(
                classify_repository_range(
                    repository.path(),
                    "fixture-apps",
                    Some(&base),
                    &head,
                    "app import"
                )
                .unwrap(),
                Eligibility::Eligible(composed_repository_paths("fixture-apps", paths.clone()))
            );
            assert_eq!(
                range.class,
                if stable {
                    RangeClass::StableBoundary {
                        stable_paths: vec![path.to_owned()],
                    }
                } else {
                    RangeClass::GenerationOnly
                }
            );
            assert_eq!(
                seeddesk_workflow::chat_range::merged_in_commits(
                    &seeddesk_workflow::chat_range::RepositoryGit::at(repository.path()),
                    &base,
                    &head,
                    None
                )
                .unwrap(),
                Vec::<String>::new()
            );
            assert!(is_ancestor(repository.path(), &imported, &head).unwrap());
        }
    }
}

#[test]
fn published_integrations_retain_exact_provenance_after_the_moving_ref_changes() {
    let fixture = TestManagerFixture::with_git_state("manager-state");
    let approved = fixture.commit("docs/approved.md", "approved\n", "approved contribution");
    update_integration_reference(&fixture.shared, &approved).unwrap();
    update_integration_reference(&fixture.shared, &fixture.base_oid).unwrap();
    assert_eq!(
        exact_reference_oid(
            fixture.repo(),
            &seeddesk_workflow::chat_range::accounted_reference(&approved).unwrap()
        )
        .unwrap(),
        Some(approved)
    );
    assert_eq!(
        exact_reference_oid(fixture.repo(), INTEGRATION_REFERENCE).unwrap(),
        Some(fixture.base_oid)
    );
}

#[test]
fn source_refusal_is_stable_for_proposals_and_requires_a_person_for_repairs() {
    let (repository, base) = initialize_repository();
    let head = commit_path(
        repository.path(),
        "src/compositor.rs",
        "#[path = \"/outside/pencil.rs\"]\nmod pencil;\n",
        "unclassifiable source",
    );
    let Eligibility::Eligible(range) =
        classify_chat_range(repository.path(), &base, &head, "proposal").unwrap()
    else {
        panic!("source refusal must remain mergeable");
    };
    assert_eq!(
        range.class,
        RangeClass::StableBoundary {
            stable_paths: vec!["src/compositor.rs".to_owned()]
        }
    );
    assert_eq!(
        classify_chat_range_within_class(repository.path(), &base, &head, "proposal", true)
            .unwrap(),
        Eligibility::Eligible(())
    );
    assert!(matches!(
        classify_chat_range_within_class(repository.path(), &base, &head, "proposal", false)
            .unwrap(),
        Eligibility::Ineligible(_)
    ));
    let decision =
        repair_paths_requiring_a_decision(repository.path(), &base, &head, &range.changed_paths)
            .unwrap();
    assert!(decision
        .source_refusal
        .as_deref()
        .unwrap()
        .contains("absolute module path"));
    assert_eq!(decision.broker_paths, range.changed_paths);
    assert!(decision.requires_explicit_decision(false));
    assert!(decision.requires_explicit_decision(true));
    // Even a trusted model must stop when the walk cannot interpret source.
    assert!(decision.needs_a_person_whatever_the_model());
    let repaired = commit_path(
        repository.path(),
        "src/compositor.rs",
        "// repaired source\n",
        "repair the source walk",
    );
    assert!(
        matches!(
            classify_chat_range_class(repository.path(), &head, &repaired, "source repair")
                .unwrap(),
            Eligibility::Eligible(RangeClass::StableBoundary { .. })
        ),
        "an old classifier's refusal at the base also costs only a preview"
    );
    let absent = "f".repeat(40);
    assert!(classify_chat_range(repository.path(), &base, &absent, "missing commit").is_err());
    assert!(repair_paths_requiring_a_decision(
        repository.path(),
        &base,
        &absent,
        &range.changed_paths
    )
    .is_err());
}

#[test]
fn a_side_dropped_by_an_earlier_published_merge_is_not_documentation_only() {
    let (repository, base) = initialize_repository();
    let root = repository.path();
    let a1 = commit_path(root, "docs/note.md", "a1\n", "A1");
    let a1_tree = git_stdout(root, ["rev-parse", &format!("{a1}^{{tree}}")]).unwrap();

    reset_hard(root, &base);
    commit_path(
        root,
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { /* side x */ }\n",
        "X code",
    );
    let side_x = commit_path(root, "root/setup.sh", "#!/bin/sh\necho x\n", "X root");

    let m1 = git_stdout(
        root,
        [
            "commit-tree",
            &a1_tree,
            "-p",
            &a1,
            "-p",
            &side_x,
            "-m",
            "M1",
        ],
    )
    .unwrap();
    let i1 = git_stdout(root, ["commit-tree", &a1_tree, "-p", &m1, "-m", "I1"]).unwrap();
    update_ref(
        root,
        &seeddesk_workflow::chat_range::accounted_reference(&i1).unwrap(),
        &i1,
    )
    .unwrap();
    update_ref(root, INTEGRATION_REFERENCE, &i1).unwrap();

    reset_hard(root, &side_x);
    let m2_contents = commit_path(root, "docs/note.md", "m2\n", "M2 contents");
    let m2_tree = git_stdout(root, ["rev-parse", &format!("{m2_contents}^{{tree}}")]).unwrap();
    let m2 = git_stdout(
        root,
        [
            "commit-tree",
            &m2_tree,
            "-p",
            &m1,
            "-p",
            &side_x,
            "-m",
            "M2",
        ],
    )
    .unwrap();

    let class = classify_chat_range_class(root, &base, &m2, "submitted proposal").unwrap();
    assert_ne!(
        class,
        Eligibility::Eligible(RangeClass::DocumentationOnly),
        "dropped side X must stay in range: {class:?}"
    );
    let Eligibility::Eligible(range) =
        classify_chat_range(root, &base, &m2, "submitted proposal").unwrap()
    else {
        panic!("expected eligible range");
    };
    assert!(
        range
            .changed_paths
            .contains(&"crates/seeddesk-desktop/src/main.rs".to_owned()),
        "{:?}",
        range.changed_paths
    );
    assert!(
        range.changed_paths.contains(&"root/setup.sh".to_owned()),
        "{:?}",
        range.changed_paths
    );
}

#[test]
fn a_hand_merged_branch_that_landed_through_a_merge_stays_in_the_range() {
    let (repository, c1) = initialize_repository();
    let root = repository.path();
    let canonical_branch = git_stdout(root, ["rev-parse", "--abbrev-ref", "HEAD"]).unwrap();
    let c2 = commit_path(root, "docs/c2.md", "c2\n", "C2");

    git_success(root, ["checkout", "-q", "-b", "branch-s", &c1], "branch S").unwrap();
    let branch_s = commit_path(
        root,
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { /* branch S */ }\n",
        "S work",
    );

    git_success(
        root,
        ["checkout", "-q", &canonical_branch],
        "return to canonical",
    )
    .unwrap();
    merge_no_ff(root, &branch_s, "land S");

    git_success(root, ["checkout", "-q", "-b", "chat", &c2], "chat from C2").unwrap();
    merge_no_ff(root, &branch_s, "hand-merge S");
    let chat_head = head_oid(root);

    let Eligibility::Eligible(range) =
        classify_chat_range(root, &c2, &chat_head, "hand-merged branch").unwrap()
    else {
        panic!("expected eligible range");
    };
    assert!(
        range
            .changed_paths
            .contains(&"crates/seeddesk-desktop/src/main.rs".to_owned()),
        "{:?}",
        range.changed_paths
    );
}
