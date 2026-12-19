use crate::{
    fixture::{run, setup_git, write, Fixture},
    AgentTree, GitCommand, Leaf, Place, Verb,
};
use std::{ffi::OsStr, fs, path::Path, process::Stdio};

fn stdout(command: GitCommand, what: &str) -> String {
    let output = run(command);
    assert!(
        output.status.success(),
        "{what} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

/// Positive control: proves plain Git triggers the nested marker so subsequent no-marker assertions
/// are meaningful.
#[test]
fn a_plain_git_status_in_the_fixture_starts_the_nested_repositorys_marker() {
    let fixture = Fixture::new();
    setup_git(&fixture.worktree, &["status", "--porcelain"]);
    assert!(fixture.marker_runs() > 0);
}

/// One row per verb: how the vocabulary test runs it on the fixture, and
/// whether it is expected to succeed there. The match has no wildcard, so a
/// new verb without a row does not compile.
fn row(verb: Verb, fixture: &Fixture, tree: &AgentTree) -> (GitCommand, bool) {
    let repository = tree.repository();
    let head = fixture.head.as_str();
    let side = fixture.side.as_str();
    let added = fixture.root.join("added");
    let added = added.to_str().unwrap();
    let command = match verb {
        Verb::RevParse => repository.rev_parse(&["--verify", "chat^{commit}"]),
        Verb::MergeBase => repository.merge_base(&[head, side]),
        Verb::CatFile => repository.cat_file(&["-p", head]),
        Verb::LsTree => repository.ls_tree(&["-r", head]),
        Verb::DiffTree => repository.diff_tree(&["-r", "-p", side, head]),
        Verb::RevList => repository.rev_list(&["--count", head]),
        Verb::ForEachRef => repository.for_each_ref(&["refs/heads/"]),
        Verb::ShowRef => repository.show_ref(&["--heads"]),
        Verb::Log => repository.log(&["-p", "-2", head]),
        Verb::Show => repository.show(&[head]),
        Verb::HashObject => repository.hash_object(&["-t", "tree", "--stdin"]),
        Verb::MergeTree => repository.merge_tree(&["--write-tree", head, side]),
        Verb::UpdateRef => repository.update_ref(&["refs/seeddesk/vocabulary", head]),
        Verb::PackRefs => repository.pack_refs(&["--all"]),
        Verb::Config => repository.config(&["--get", "core.bare"]),
        Verb::WorktreeAdd => repository.worktree_add(&["--quiet", "--detach", added, head]),
        Verb::WorktreeRemove => repository.worktree_remove(&["--force", added]),
        Verb::WorktreePrune => repository.worktree_prune(&[]),
        Verb::WorktreeList => repository.worktree_list(&["--porcelain", "-z"]),
        Verb::HeadRevParse => tree.head_rev_parse(&["--verify", "HEAD^{commit}"]),
        Verb::SymbolicRef => tree.symbolic_ref(&["--quiet", "HEAD"]),
        Verb::SetSymbolicRef => tree.set_symbolic_ref("refs/heads/chat", "vocabulary"),
        Verb::Status => tree.status(&["--porcelain=v1", "-z", "--untracked-files=all"]),
        Verb::Diff => tree.diff(&["-p", "--no-renames", head, "--"]),
        Verb::DiffIndex => tree.diff_index(&["-p", "HEAD"]),
        Verb::DiffFiles => tree.diff_files(&["-p"]),
        Verb::LsFiles => tree.ls_files(&["--others", "--exclude-standard", "-z"]),
        // A file and nothing differ: Git answers 1.
        Verb::UntrackedDiff => {
            return (
                tree.untracked_diff("file.txt", &["--no-color"]).unwrap(),
                false,
            )
        }
        Verb::Merge => tree.merge(
            side,
            "Merge the side branch",
            &["--no-ff", "--no-progress"],
            &crate::submodule_names(&std::fs::read(fixture.worktree.join(".gitmodules")).unwrap()),
        ),
        // Nothing is left to abort after the merge above; Git says so.
        Verb::MergeAbort => return (tree.merge_abort().unwrap(), false),
        Verb::Reset => tree.reset(&["--hard", "--quiet", "HEAD"]),
        Verb::Checkout => tree.checkout(&["--quiet", "HEAD", "--", "file.txt"]),
        Verb::ReadTree => tree.read_tree(&["HEAD"]),
        Verb::Clean => tree.clean(&["-d", "--force", "--quiet"]),
    };
    (command.unwrap(), true)
}

#[test]
fn every_verb_runs_on_the_fixture_and_no_program_of_the_nested_repository_starts() {
    let fixture = Fixture::new();
    let tree = fixture.tree();
    let mut seen = std::collections::HashSet::new();
    for verb in Verb::ALL {
        assert!(seen.insert(verb), "{verb:?} stands twice in Verb::ALL");
        let (mut command, succeeds) = row(verb, &fixture, &tree);
        command.command_mut().stdin(Stdio::null());
        assert_eq!(command.verb(), verb);
        let output = run(command);
        assert_eq!(
            output.status.success(),
            succeeds,
            "{verb:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        fixture.assert_no_marker(&format!("{verb:?}"));
    }
    let parents = stdout(
        tree.repository()
            .rev_list(&["--parents", "-n", "1", "chat"])
            .unwrap(),
        "read the merge's parents",
    );
    assert_eq!(parents.split_whitespace().count(), 3, "{parents}");
}

#[test]
fn a_rewritten_commondir_steers_neither_configuration_nor_shared_names() {
    let fixture = Fixture::new();
    let tree = fixture.tree();
    let other = fixture.root.join("other");
    fs::create_dir(&other).unwrap();
    setup_git(&other, &["init", "--quiet"]);
    write(&other.join("elsewhere.txt"), b"elsewhere\n");
    setup_git(&other, &["add", "elsewhere.txt"]);
    setup_git(&other, &["commit", "--quiet", "-m", "elsewhere"]);
    setup_git(&other, &["branch", "chat"]);
    let marker = fixture.root.join("marker-fsmonitor");
    setup_git(
        &other,
        &["config", "core.fsmonitor", marker.to_str().unwrap()],
    );
    setup_git(
        &other,
        &["config", "core.hooksPath", fixture.root.to_str().unwrap()],
    );
    write(
        &tree.private_path().join("commondir"),
        format!("{}\n", other.join(".git").display()).as_bytes(),
    );

    // Git's ref store follows `commondir` even with `GIT_COMMON_DIR` set; work-tree commands may
    // fail or see `other`'s commit, but must never run `other`'s marker.
    run(tree.status(&["--porcelain=v1", "-z"]).unwrap());
    run(tree.diff(&["--name-only", "--"]).unwrap());
    run(tree.diff(&["--name-only", &fixture.head, "--"]).unwrap());
    fixture.assert_no_marker("a run with a rewritten commondir");
    let resolved = stdout(
        tree.repository()
            .rev_parse(&["--verify", "chat^{commit}"])
            .unwrap(),
        "resolve the chat's branch",
    );
    assert_eq!(resolved.trim(), fixture.head);
}

#[test]
fn per_worktree_configuration_is_refused_when_opening() {
    let fixture = Fixture::new();
    setup_git(
        &fixture.root.join("repository"),
        &["config", "extensions.worktreeConfig", "true"],
    );
    let folder = fs::File::open(&fixture.chat_folder).unwrap();
    let refused = AgentTree::open(
        &fixture.repository(),
        Place::Below {
            folder: std::os::fd::AsFd::as_fd(&folder),
            folder_path: &fixture.chat_folder,
            name: OsStr::new("work"),
        },
        Leaf::Recorded(&fixture.pointer),
    )
    .unwrap_err()
    .to_string();
    assert_eq!(
        refused,
        format!(
            "Git's per-worktree configuration (`extensions.worktreeConfig`) is switched on in {}. \
             SeedDesk does not run Git on a chat's worktree with it, because a chat's agent can \
             write that file.",
            fixture.common.display()
        )
    );
}

#[test]
fn a_worktree_moved_after_opening_is_refused_before_git_runs() {
    let fixture = Fixture::new();
    let tree = fixture.tree();
    fs::rename(&fixture.worktree, fixture.chat_folder.join("moved")).unwrap();
    std::os::unix::fs::symlink(&fixture.outside, &fixture.worktree).unwrap();
    let refused = tree.reset(&["--hard", "HEAD"]).unwrap_err().to_string();
    assert_eq!(
        refused,
        format!(
            "The worktree folder {} was moved or replaced; SeedDesk ran no Git in it.",
            fixture.worktree.display()
        )
    );
    assert!(tree.diff(&["--name-only"]).is_err());
    // Commands without a work tree open no name an agent can swap.
    assert!(tree.head_rev_parse(&["HEAD"]).is_ok());
    assert!(
        fixture.open_tree().is_err(),
        "a link at the worktree's name is never opened"
    );
    assert_eq!(
        fs::read(fixture.outside.join("secret.txt")).unwrap(),
        b"outside content\n"
    );
}

/// Another worktree of the same repository, `chats/chat-2/other`, whose
/// private directory a `.git` copied into the chat's worktree would name.
fn second_worktree(fixture: &Fixture) -> std::path::PathBuf {
    let second = fixture.root.join("chats/chat-2/other");
    fs::create_dir_all(second.parent().unwrap()).unwrap();
    setup_git(
        &fixture.root.join("repository"),
        &[
            "worktree",
            "add",
            "--quiet",
            "--detach",
            second.to_str().unwrap(),
            &fixture.head,
        ],
    );
    second
}

#[test]
fn a_pointer_to_another_worktrees_private_directory_is_refused_both_ways() {
    let fixture = Fixture::new();
    let second = second_worktree(&fixture);
    let foreign = fs::read(second.join(".git")).unwrap();
    write(&fixture.worktree.join(".git"), &foreign);

    let folder = fs::File::open(&fixture.chat_folder).unwrap();
    let recorded = AgentTree::open(
        &fixture.repository(),
        Place::Below {
            folder: std::os::fd::AsFd::as_fd(&folder),
            folder_path: &fixture.chat_folder,
            name: OsStr::new("work"),
        },
        Leaf::Recorded(&fixture.pointer),
    );
    assert!(recorded
        .unwrap_err()
        .to_string()
        .contains("no longer matches the one recorded"));

    let back = AgentTree::open(
        &fixture.repository(),
        Place::Path(&fixture.worktree),
        Leaf::BackPointer,
    );
    assert!(back
        .unwrap_err()
        .to_string()
        .contains("belongs to another worktree"));
}

#[test]
fn the_merge_managers_form_opens_a_worktree_whose_private_directory_names_it() {
    let fixture = Fixture::new();
    let tree = AgentTree::open(
        &fixture.repository(),
        Place::Path(&fixture.worktree),
        Leaf::BackPointer,
    )
    .unwrap();
    assert_eq!(tree.leaf(), OsStr::new("work"));
    let head = stdout(
        tree.head_rev_parse(&["--verify", "HEAD^{commit}"]).unwrap(),
        "read HEAD",
    );
    assert_eq!(head.trim(), fixture.head);
    // A link anywhere on the way is refused.
    let linked = fixture.root.join("linked-chats");
    std::os::unix::fs::symlink(&fixture.chat_folder, &linked).unwrap();
    assert!(AgentTree::open(
        &fixture.repository(),
        Place::Path(&linked.join("work")),
        Leaf::BackPointer,
    )
    .is_err());
    assert!(Path::new(&linked).exists());
}

fn make_marker_script(markers: &Path, name: &str) -> std::path::PathBuf {
    let script = markers.parent().unwrap().join(format!("marker-{name}.sh"));
    write(
        &script,
        format!(
            "#!/bin/sh\n: > '{}/{name}-'\"$$\"\nexit 1\n",
            markers.display()
        )
        .as_bytes(),
    );
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    script
}

fn relative_path_to(target: &Path) -> std::path::PathBuf {
    let cwd = std::env::current_dir().unwrap();
    let mut relative = std::path::PathBuf::new();
    for _ in cwd.components().skip(1) {
        relative.push("..");
    }
    relative.push(target.strip_prefix("/").unwrap());
    relative
}

#[test]
fn own_git_directory_and_own_repository_git_accept_and_refuse_expected_shapes() {
    let fixture = Fixture::new();
    let main_repo = fixture.root.join("repository");
    let sub = main_repo.join("subdir");
    fs::create_dir(&sub).unwrap();

    // Accepted: main checkout, bare/Git directory directly, --separate-git-dir,
    // and a relative path to a main checkout.
    assert_eq!(
        fs::canonicalize(crate::own_git_directory(&main_repo).unwrap()).unwrap(),
        fs::canonicalize(&fixture.common).unwrap()
    );
    assert_eq!(
        fs::canonicalize(crate::own_git_directory(&fixture.common).unwrap()).unwrap(),
        fs::canonicalize(&fixture.common).unwrap()
    );
    let relative = relative_path_to(&main_repo);
    assert!(relative.is_relative());
    assert_eq!(
        fs::canonicalize(crate::own_git_directory(&relative).unwrap()).unwrap(),
        fs::canonicalize(&fixture.common).unwrap()
    );
    let rel_output = crate::own_repository_git(&relative)
        .unwrap()
        .args(["rev-parse", "HEAD"])
        .output()
        .unwrap();
    assert!(
        rel_output.status.success(),
        "relative own_repository_git failed: {}",
        String::from_utf8_lossy(&rel_output.stderr)
    );

    let separate_work = fixture.root.join("separate-work");
    let separate_git = fixture.root.join("separate-git");
    fs::create_dir(&separate_work).unwrap();
    setup_git(
        &separate_work,
        &[
            "init",
            "--quiet",
            &format!("--separate-git-dir={}", separate_git.display()),
        ],
    );
    assert_eq!(
        fs::canonicalize(crate::own_git_directory(&separate_work).unwrap()).unwrap(),
        fs::canonicalize(&separate_git).unwrap()
    );
    let sep_output = crate::own_repository_git(&separate_work)
        .unwrap()
        .args(["rev-parse", "--is-inside-work-tree"])
        .output()
        .unwrap();
    assert!(sep_output.status.success());
    assert_eq!(String::from_utf8_lossy(&sep_output.stdout).trim(), "true");

    // Refused: subfolder, linked worktree, and linked worktree's private dir.
    assert!(crate::own_git_directory(&sub).is_err());
    assert!(crate::own_repository_git(&sub).is_err());

    let linked_error = crate::own_git_directory(&fixture.worktree)
        .unwrap_err()
        .to_string();
    assert!(
        linked_error.contains("this is a linked worktree; SeedDesk reads it through `AgentTree`"),
        "{linked_error}"
    );
    let linked_cmd_error = crate::own_repository_git(&fixture.worktree)
        .unwrap_err()
        .to_string();
    assert!(
        linked_cmd_error
            .contains("this is a linked worktree; SeedDesk reads it through `AgentTree`"),
        "{linked_cmd_error}"
    );

    let private_dir = fixture.tree().private_path().to_path_buf();
    let private_error = crate::own_git_directory(&private_dir)
        .unwrap_err()
        .to_string();
    assert!(
        private_error.contains("this is a linked worktree; SeedDesk reads it through `AgentTree`"),
        "{private_error}"
    );
}

#[test]
fn own_repository_git_starts_no_repository_named_programs() {
    let directory = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(directory.path()).unwrap();
    let markers = root.join("markers");
    fs::create_dir(&markers).unwrap();

    let fsmonitor = make_marker_script(&markers, "fsmonitor");
    let gpg = make_marker_script(&markers, "gpg");
    let cred = make_marker_script(&markers, "credential");
    let uploadpack = make_marker_script(&markers, "uploadpack");
    let hooks_dir = root.join("hooks");
    fs::create_dir(&hooks_dir).unwrap();
    for hook_name in ["post-checkout", "pre-commit", "reference-transaction"] {
        let hook = hooks_dir.join(hook_name);
        write(
            &hook,
            format!(
                "#!/bin/sh\n: > '{}/hook-{hook_name}-'\"$$\"\nexit 1\n",
                markers.display()
            )
            .as_bytes(),
        );
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    }

    // Main checkout with a nested repository holding a fsmonitor marker.
    let repo = root.join("repo");
    fs::create_dir(&repo).unwrap();
    setup_git(&repo, &["init", "--quiet"]);
    write(&repo.join("a.txt"), b"hello\n");
    write(&repo.join("b.txt"), b"world\n");
    setup_git(&repo, &["add", "a.txt", "b.txt"]);
    setup_git(&repo, &["commit", "--quiet", "-m", "initial"]);
    let head = setup_git(&repo, &["rev-parse", "HEAD"]);

    let nested = repo.join("nested");
    fs::create_dir(&nested).unwrap();
    setup_git(&nested, &["init", "--quiet"]);
    write(&nested.join("inner.txt"), b"inside\n");
    setup_git(&nested, &["add", "inner.txt"]);
    setup_git(&nested, &["commit", "--quiet", "-m", "inner"]);
    setup_git(
        &nested,
        &["config", "core.fsmonitor", fsmonitor.to_str().unwrap()],
    );
    setup_git(&repo, &["add", "nested"]);

    // Arm the checkout's own configuration with all five program hooks plus
    // a promisor remote pointing to a missing object via file:// uploadpack.
    let missing_blob = setup_git(&repo, &["rev-parse", "HEAD:b.txt"]);
    let promisor_source = root.join("promisor-remote");
    fs::create_dir(&promisor_source).unwrap();
    setup_git(&promisor_source, &["init", "--quiet", "--bare"]);
    setup_git(
        &repo,
        &["config", "core.fsmonitor", fsmonitor.to_str().unwrap()],
    );
    setup_git(
        &repo,
        &["config", "core.hooksPath", hooks_dir.to_str().unwrap()],
    );
    setup_git(&repo, &["config", "gpg.program", gpg.to_str().unwrap()]);
    setup_git(&repo, &["config", "log.showSignature", "true"]);
    setup_git(
        &repo,
        &["config", "credential.helper", cred.to_str().unwrap()],
    );
    setup_git(&repo, &["config", "core.askPass", cred.to_str().unwrap()]);
    setup_git(
        &repo,
        &[
            "config",
            "remote.origin.url",
            &format!("file://{}", promisor_source.display()),
        ],
    );
    setup_git(&repo, &["config", "remote.origin.promisor", "true"]);
    setup_git(
        &repo,
        &["config", "remote.origin.partialclonefilter", "blob:none"],
    );
    setup_git(
        &repo,
        &[
            "config",
            "remote.origin.uploadpack",
            uploadpack.to_str().unwrap(),
        ],
    );

    // Run status, log, show, and worktree add through own_repository_git.
    let status_out = crate::own_repository_git(&repo)
        .unwrap()
        .args(["status", "--porcelain"])
        .output()
        .unwrap();
    assert!(
        status_out.status.success(),
        "{}",
        String::from_utf8_lossy(&status_out.stderr)
    );

    let log_out = crate::own_repository_git(&repo)
        .unwrap()
        .args(["log", "-1", "--format=%H"])
        .output()
        .unwrap();
    assert!(log_out.status.success());
    assert_eq!(String::from_utf8_lossy(&log_out.stdout).trim(), head);

    let show_out = crate::own_repository_git(&repo)
        .unwrap()
        .args(["show", "--no-patch", "--format=%H", &head])
        .output()
        .unwrap();
    assert!(show_out.status.success());
    assert_eq!(String::from_utf8_lossy(&show_out.stdout).trim(), head);

    let wt = root.join("added-wt");
    let wt_out = crate::own_repository_git(&repo)
        .unwrap()
        .args([
            "worktree",
            "add",
            "--quiet",
            "--detach",
            wt.to_str().unwrap(),
            &head,
        ])
        .output()
        .unwrap();
    assert!(
        wt_out.status.success(),
        "{}",
        String::from_utf8_lossy(&wt_out.stderr)
    );

    // Delete b.txt's loose blob object so `show` must try fetching from the
    // promisor remote; GIT_ALLOW_PROTOCOL=https refuses file:// without
    // starting uploadpack.
    let loose = repo
        .join(".git/objects")
        .join(&missing_blob[..2])
        .join(&missing_blob[2..]);
    fs::remove_file(&loose).unwrap();
    let missing_out = crate::own_repository_git(&repo)
        .unwrap()
        .args(["show", &missing_blob])
        .output()
        .unwrap();
    assert!(!missing_out.status.success());

    let ran: Vec<_> = fs::read_dir(&markers)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        ran.is_empty(),
        "own_repository_git started markers: {ran:?}"
    );
}

#[test]
fn own_repository_git_keeps_global_push_instead_of() {
    const CHILD_ENV: &str = "SEEDDESK_TEST_OWN_GIT_GLOBAL_PUSH_CHILD";
    const TEST_NAME: &str = "tests::own_repository_git_keeps_global_push_instead_of";
    if std::env::var_os(CHILD_ENV).is_none() {
        let directory = tempfile::tempdir().unwrap();
        let global_config = directory.path().join("gitconfig");
        write(
            &global_config,
            b"[url \"git@example.invalid:rewritten/\"]\n\tpushInsteadOf = https://example.invalid/original/\n",
        );
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", TEST_NAME])
            .env(CHILD_ENV, "1")
            .env("GIT_CONFIG_GLOBAL", &global_config)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(
            child.status.success(),
            "child failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&child.stdout),
            String::from_utf8_lossy(&child.stderr)
        );
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let repo = directory.path().join("repo");
    fs::create_dir(&repo).unwrap();
    setup_git(&repo, &["init", "--quiet"]);
    setup_git(
        &repo,
        &[
            "remote",
            "add",
            "origin",
            "https://example.invalid/original/project.git",
        ],
    );
    let output = crate::own_repository_git(&repo)
        .unwrap()
        .args(["remote", "get-url", "--push", "origin"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "git@example.invalid:rewritten/project.git"
    );
}
