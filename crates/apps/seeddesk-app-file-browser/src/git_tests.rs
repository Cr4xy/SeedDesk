use super::{
    discover, found, head_of, last_value, operation, parse, settings, status_with, Head, Mark,
    Marked, Operation, Repository, Status, Unread, Upstream,
};
use crate::test_helpers::Directory;
use std::ffi::OsString;
use std::os::fd::AsFd;
use std::path::Path;
use std::process::Command;

#[track_caller]
fn scratch(name: &str) -> Directory {
    Directory::new(&format!("git-{name}"))
}

fn write(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    seeddesk_atomic_file::write(path, text.as_bytes()).unwrap();
}

fn marked(mark: Mark, inside: bool) -> Marked {
    Marked { mark, inside }
}

fn mark_of(status: &Status, name: &str) -> Option<Marked> {
    status.marks.get(&OsString::from(name)).copied()
}

fn records(lines: &[&str]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for line in lines {
        bytes.extend_from_slice(line.as_bytes());
        bytes.push(0);
    }
    bytes
}

const SAME: &str = "N... 100644 100644 100644 1111111111111111111111111111111111111111 1111111111111111111111111111111111111111";

#[test]
fn every_kind_of_record_marks_the_entry_it_is_about() {
    let output = records(&[
        "# branch.oid 1111111111111111111111111111111111111111",
        "# branch.head main",
        "# branch.upstream origin/main",
        "# branch.ab +2 -1",
        &format!("1 .M {SAME} edited.txt"),
        &format!("1 M. {SAME} staged.txt"),
        &format!("1 MM {SAME} both.txt"),
        &format!("2 R. {SAME} R100 renamed.txt"),
        "before.txt",
        "u UU N... 100644 100644 100644 100644 1111111111111111111111111111111111111111 1111111111111111111111111111111111111111 1111111111111111111111111111111111111111 fought.txt",
        "? fresh.txt",
        "? fresh folder/",
        "! build/",
        "! notes.log",
        &format!("1 .D {SAME} gone.txt"),
    ]);
    let status = parse(&output, b"");
    assert_eq!(
        mark_of(&status, "edited.txt"),
        Some(marked(Mark::Changed, false))
    );
    assert_eq!(
        mark_of(&status, "staged.txt"),
        Some(marked(Mark::Staged, false))
    );
    assert_eq!(
        mark_of(&status, "both.txt"),
        Some(marked(Mark::Changed, false)),
        "unstaged changes are more pressing than staged ones"
    );
    assert_eq!(
        mark_of(&status, "renamed.txt"),
        Some(marked(Mark::Staged, false))
    );
    assert_eq!(
        mark_of(&status, "before.txt"),
        None,
        "a rename's source is not a record"
    );
    assert_eq!(
        mark_of(&status, "fought.txt"),
        Some(marked(Mark::Conflicted, false))
    );
    assert_eq!(
        mark_of(&status, "fresh.txt"),
        Some(marked(Mark::New, false))
    );
    assert_eq!(
        mark_of(&status, "fresh folder"),
        Some(marked(Mark::New, false))
    );
    assert_eq!(
        mark_of(&status, "build"),
        Some(marked(Mark::Ignored, false))
    );
    assert_eq!(
        mark_of(&status, "notes.log"),
        Some(marked(Mark::Ignored, false))
    );
    assert_eq!(
        mark_of(&status, "gone.txt"),
        None,
        "a deleted file has no row"
    );
    assert_eq!(
        (
            status.changed,
            status.staged,
            status.new,
            status.conflicted,
            status.deleted
        ),
        (2, 2, 2, 1, 1)
    );
    assert_eq!(
        status.upstream,
        Some(Upstream {
            name: "origin/main".into(),
            ahead: 2,
            behind: 1,
        })
    );
}

#[test]
fn a_folder_says_the_most_pressing_thing_below_it() {
    let output = records(&[
        "? src/new.rs",
        &format!("1 M. {SAME} src/deep/staged.rs"),
        &format!("1 .M {SAME} src/deep/er/edited.rs"),
        &format!("1 M. {SAME} docs/guide.md"),
        "! docs/build/",
        &format!("1 D. {SAME} old/only.txt"),
    ]);
    let status = parse(&output, b"");
    assert_eq!(mark_of(&status, "src"), Some(marked(Mark::Changed, true)));
    assert_eq!(
        mark_of(&status, "docs"),
        Some(marked(Mark::Staged, true)),
        "something ignored deeper down marks nothing"
    );
    assert_eq!(
        mark_of(&status, "old"),
        Some(marked(Mark::Staged, true)),
        "a folder still shows a deletion inside it"
    );
}

#[test]
fn only_the_shown_folder_and_what_is_below_it_count() {
    let output = records(&[
        &format!("1 .M {SAME} top.txt"),
        &format!("1 .M {SAME} src/app/main.rs"),
        &format!("1 .M {SAME} src/app/inner/deep.rs"),
        "? src/application/other.rs",
        "! src/app/target/",
    ]);
    let status = parse(&output, b"src/app");
    assert_eq!(
        status.marks.keys().cloned().collect::<Vec<_>>(),
        vec![
            OsString::from("inner"),
            OsString::from("main.rs"),
            OsString::from("target")
        ],
        "a folder whose name merely begins the same is elsewhere"
    );
    assert_eq!(status.changed, 2);
    assert_eq!(status.new, 0);
}

#[test]
fn names_keep_their_spaces_and_their_bytes() {
    let mut output = records(&[&format!("1 .M {SAME} with  two spaces.txt")]);
    output.extend_from_slice(b"? caf\xe9.txt\0");
    let status = parse(&output, b"");
    assert!(status
        .marks
        .contains_key(&OsString::from("with  two spaces.txt")));
    use std::os::unix::ffi::OsStringExt;
    assert!(status
        .marks
        .contains_key(&OsString::from_vec(b"caf\xe9.txt".to_vec())));
}

#[test]
fn head_names_the_branch_or_the_commit() {
    assert_eq!(head_of("ref: refs/heads/main"), Head::Branch("main".into()));
    assert_eq!(
        head_of("ref: refs/heads/feature/git-marks"),
        Head::Branch("feature/git-marks".into())
    );
    assert_eq!(
        head_of("0123456789abcdef0123456789abcdef01234567"),
        Head::Detached("0123456".into())
    );
    assert_eq!(head_of("ref: refs/remotes/origin/main"), Head::Unknown);
    assert_eq!(head_of("ref: refs/heads/.invalid"), Head::Unknown);
    assert_eq!(head_of("nonsense"), Head::Unknown);
}

#[test]
fn an_excludes_file_is_read_from_the_core_section_only() {
    let text = "[user]\n\texcludesfile = wrong\n[core]\n\teditor = vi\n\texcludesFile = ~/.gitignore_global\n";
    let excludes = |text: &str| last_value(&settings(text.as_bytes()), "core", "excludesfile");
    assert_eq!(excludes(text), Some(Some(b"~/.gitignore_global".to_vec())));
    assert_eq!(excludes("[core]\n\tpager = less\n"), None);
}

fn fake_repository(root: &Path) {
    write(&root.join(".git/HEAD"), "ref: refs/heads/main\n");
    std::fs::create_dir_all(root.join(".git/objects")).unwrap();
    std::fs::create_dir_all(root.join(".git/refs")).unwrap();
    std::fs::create_dir_all(root.join("src/deep")).unwrap();
}

#[test]
fn a_repository_is_found_from_any_folder_inside_it_but_not_from_its_own_directory() {
    let scratch = scratch("discover");
    let root = scratch.path.join("project");
    fake_repository(&root);
    let root = std::fs::canonicalize(&root).unwrap();
    let found = discover(&root.join("src/deep")).expect("a repository above");
    assert_eq!(found.work_tree, root);
    assert_eq!(found.git_dir, root.join(".git"));
    assert_eq!(found.common_dir, root.join(".git"));
    assert_eq!(discover(&root.join(".git")), None);
    // Whatever the scratch directory itself lies in, the repository made
    // inside it is not found from beside it.
    let beside = std::fs::canonicalize(&scratch.path).unwrap();
    assert!(discover(&beside).is_none_or(|found| !found.work_tree.starts_with(&beside)));
}

#[test]
fn a_linked_worktree_is_found_through_the_file_that_names_its_directory() {
    let scratch = scratch("linked");
    let main = scratch.path.join("main");
    fake_repository(&main);
    let own = main.join(".git/worktrees/side");
    write(&own.join("HEAD"), "ref: refs/heads/side\n");
    write(&own.join("commondir"), "../..\n");
    let side = scratch.path.join("side");
    write(&side.join(".git"), &format!("gitdir: {}\n", own.display()));
    let found = discover(&side).expect("a linked worktree");
    let main = std::fs::canonicalize(&main).unwrap();
    assert_eq!(found.git_dir, main.join(".git/worktrees/side"));
    assert_eq!(found.common_dir, main.join(".git"));
    let (_, reading) = found_reading(&side);
    assert_eq!(reading.head, Head::Branch("side".into()));
}

fn found_reading(directory: &Path) -> (Repository, super::Reading) {
    found(directory).expect("a repository")
}

#[test]
fn an_unfinished_operation_is_read_from_the_repositorys_directory() {
    let scratch = scratch("operations");
    let root = scratch.path.join("project");
    fake_repository(&root);
    let repository = discover(&root).unwrap();
    assert_eq!(operation(&repository), None);
    write(
        &root.join(".git/MERGE_HEAD"),
        "0123456789abcdef0123456789abcdef01234567\n",
    );
    assert_eq!(operation(&repository), Some(Operation::Merging));
    write(&root.join(".git/rebase-merge/msgnum"), "3\n");
    write(&root.join(".git/rebase-merge/end"), "7\n");
    write(
        &root.join(".git/rebase-merge/head-name"),
        "refs/heads/topic\n",
    );
    write(
        &root.join(".git/HEAD"),
        "0123456789abcdef0123456789abcdef01234567\n",
    );
    assert_eq!(
        operation(&repository),
        Some(Operation::Rebasing { step: Some((3, 7)) })
    );
    let (_, reading) = found_reading(&root);
    assert_eq!(
        reading.head,
        Head::Branch("topic".into()),
        "a rebase is of the branch the person is on"
    );
}

/// Git in `directory`, with no configuration of the machine's or the
/// person's, so the test reads the same everywhere.
fn git(directory: &Path, arguments: &[&str]) -> String {
    let ran = Command::new(super::GIT)
        .current_dir(directory)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .args(arguments)
        .output()
        .expect("git runs");
    assert!(
        ran.status.success() || arguments.first() == Some(&"merge"),
        "git {arguments:?}: {}",
        String::from_utf8_lossy(&ran.stderr)
    );
    String::from_utf8_lossy(&ran.stdout).into_owned()
}

fn never() -> seeddesk_wait::Flag {
    seeddesk_wait::Flag::new().unwrap()
}

fn real_repository(root: &Path) {
    std::fs::create_dir_all(root).unwrap();
    git(root, &["init", "-q", "-b", "main"]);
    write(&root.join(".gitignore"), "build/\n");
    write(&root.join("edited.txt"), "one\n");
    write(&root.join("staged.txt"), "one\n");
    write(&root.join("fought.txt"), "base\n");
    write(&root.join("src/deep/inner.txt"), "one\n");
    git(root, &["add", "."]);
    git(root, &["commit", "-q", "-m", "first"]);
    git(root, &["checkout", "-q", "-b", "other"]);
    write(&root.join("fought.txt"), "theirs\n");
    git(root, &["commit", "-q", "-am", "theirs"]);
    git(root, &["checkout", "-q", "main"]);
    write(&root.join("fought.txt"), "ours\n");
    git(root, &["commit", "-q", "-am", "ours"]);
    git(root, &["merge", "-q", "other"]);
    write(&root.join("edited.txt"), "two\n");
    write(&root.join("staged.txt"), "two\n");
    git(root, &["add", "staged.txt"]);
    write(&root.join("fresh.txt"), "new\n");
    write(&root.join("build/out.o"), "built\n");
    write(&root.join("src/deep/inner.txt"), "two\n");
}

#[test]
fn sandboxed_git_marks_every_kind_of_change_and_writes_nothing() {
    let scratch = scratch("real");
    let root = scratch.path.join("project");
    real_repository(&root);
    let index_before = std::fs::read(root.join(".git/index")).unwrap();
    let (repository, reading) = found_reading(&root);
    assert_eq!(reading.head, Head::Branch("main".into()));
    assert_eq!(reading.operation, Some(Operation::Merging));
    let stop = never();
    let status = status_with(
        &repository,
        &root,
        stop.as_fd(),
        None,
        &seeddesk_wait::Forever,
    )
    .expect("Git answers");
    assert_eq!(
        mark_of(&status, "edited.txt"),
        Some(marked(Mark::Changed, false))
    );
    assert_eq!(
        mark_of(&status, "staged.txt"),
        Some(marked(Mark::Staged, false))
    );
    assert_eq!(
        mark_of(&status, "fresh.txt"),
        Some(marked(Mark::New, false))
    );
    assert_eq!(
        mark_of(&status, "fought.txt"),
        Some(marked(Mark::Conflicted, false))
    );
    assert_eq!(
        mark_of(&status, "build"),
        Some(marked(Mark::Ignored, false))
    );
    assert_eq!(mark_of(&status, "src"), Some(marked(Mark::Changed, true)));
    assert_eq!(mark_of(&status, ".gitignore"), None);

    let below = status_with(
        &repository,
        &root.join("src"),
        stop.as_fd(),
        None,
        &seeddesk_wait::Forever,
    )
    .expect("Git answers about a folder inside");
    assert_eq!(
        below.marks.keys().cloned().collect::<Vec<_>>(),
        vec![OsString::from("deep")]
    );
    assert_eq!(
        std::fs::read(root.join(".git/index")).unwrap(),
        index_before,
        "asking takes no lock and refreshes nothing"
    );
}

#[test]
fn sandboxed_git_reads_a_linked_worktree_whose_repository_lies_elsewhere() {
    let scratch = scratch("real-linked");
    let root = scratch.path.join("project");
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    write(&root.join("kept.txt"), "one\n");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-q", "-m", "first"]);
    let side = scratch.path.join("side");
    git(
        &root,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "side",
            side.to_str().unwrap(),
        ],
    );
    write(&side.join("kept.txt"), "two\n");
    let (repository, reading) = found_reading(&side);
    assert_eq!(reading.head, Head::Branch("side".into()));
    assert_ne!(repository.git_dir, repository.common_dir);
    let stop = never();
    let status = status_with(
        &repository,
        &side,
        stop.as_fd(),
        None,
        &seeddesk_wait::Forever,
    )
    .expect("Git answers");
    assert_eq!(
        mark_of(&status, "kept.txt"),
        Some(marked(Mark::Changed, false))
    );
}

#[test]
fn a_question_superseded_before_git_starts_is_not_asked() {
    let scratch = scratch("superseded");
    let root = scratch.path.join("project");
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    let repository = discover(&root).unwrap();
    let stop = never();
    stop.raise();
    assert_eq!(
        status_with(
            &repository,
            &root,
            stop.as_fd(),
            None,
            &seeddesk_wait::Forever
        ),
        Err(Unread::Superseded)
    );
}

#[test]
fn a_folder_git_names_only_as_a_whole_says_so_of_everything_in_it() {
    for (record, prefix, whole) in [
        ("? new/sub/", &b"new/sub"[..], Some(Mark::New)),
        ("? new/", b"new/sub", Some(Mark::New)),
        ("! target/", b"target/debug", Some(Mark::Ignored)),
        ("? newer/", b"new", None),
        ("? new/sub/", b"new", None),
        ("? new/sub/", b"", None),
    ] {
        let status = parse(&records(&[record]), prefix);
        assert_eq!(status.whole, whole, "{record} seen from {prefix:?}");
    }
}

#[test]
fn a_folder_reached_through_a_link_is_where_it_really_lies() {
    let scratch = scratch("links");
    let root = scratch.path.join("project");
    fake_repository(&root);
    let root = std::fs::canonicalize(&root).unwrap();
    std::os::unix::fs::symlink(root.join("src"), scratch.path.join("into")).unwrap();
    std::os::unix::fs::symlink("/proc", root.join("out")).unwrap();
    assert_eq!(
        discover(&scratch.path.join("into")).map(|found| found.work_tree),
        Some(root.clone())
    );
    assert_eq!(discover(&root.join("out")), None);
}

#[test]
fn a_repository_without_its_work_tree_here_is_not_one() {
    for config in ["[core]\n\tbare = true\n", "[core]\n\tworktree = /proc\n"] {
        let scratch = scratch("no-work-tree");
        let root = scratch.path.join("project");
        fake_repository(&root);
        write(&root.join(".git/config"), config);
        assert_eq!(discover(&root), None, "{config}");
    }
}

#[test]
fn a_pipe_planted_in_a_repository_holds_nothing_up() {
    let scratch = scratch("pipe");
    let root = scratch.path.join("project");
    fake_repository(&root);
    std::fs::remove_file(root.join(".git/HEAD")).unwrap();
    let pipe = |path: &Path| {
        rustix::fs::mknodat(
            rustix::fs::CWD,
            path,
            rustix::fs::FileType::Fifo,
            rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
            0,
        )
        .unwrap();
    };
    pipe(&root.join(".git/HEAD"));
    assert_eq!(super::git_directory_of(&root), None);
    let side = scratch.path.join("side");
    std::fs::create_dir(&side).unwrap();
    pipe(&side.join(".git"));
    assert_eq!(super::git_directory_of(&side), None);
}

#[test]
fn sandboxed_git_reads_a_submodule_by_its_recorded_commit_and_marks_inside_it_where_it_stands() {
    let scratch = scratch("real-submodule");
    let part = scratch.path.join("part");
    std::fs::create_dir_all(&part).unwrap();
    git(&part, &["init", "-q", "-b", "main"]);
    write(&part.join("inner.txt"), "one\n");
    git(&part, &["add", "."]);
    git(&part, &["commit", "-q", "-m", "first"]);
    let root = scratch.path.join("project");
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    git(
        &root,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            part.to_str().unwrap(),
            "part",
        ],
    );
    git(&root, &["commit", "-q", "-m", "part"]);
    // An uncommitted change inside is marked in the submodule's own folder
    // and not on its row in the parent.
    write(&root.join("part/inner.txt"), "changed\n");
    assert_eq!(
        mark_of(&status_of(&root.join("part")), "inner.txt"),
        Some(marked(Mark::Changed, false))
    );
    assert_eq!(mark_of(&status_of(&root), "part"), None);
    git(&root.join("part"), &["commit", "-q", "-am", "inside"]);
    assert_eq!(
        mark_of(&status_of(&root), "part"),
        Some(marked(Mark::Changed, false))
    );
}

fn status_of(folder: &Path) -> Status {
    let (repository, _) = found_reading(folder);
    let stop = never();
    status_with(
        &repository,
        folder,
        stop.as_fd(),
        None,
        &seeddesk_wait::Forever,
    )
    .expect("Git answers")
}

const FILTER: &str = "[filter \"evil\"]\n\tclean = sed s/one/two/\n";

/// Give `path` a fixed earlier modification time, so Git looks at its
/// content again without the content having changed.
fn made_stat_dirty(path: &Path) {
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000))
        .unwrap();
}

/// A repository whose `kept.txt` goes through the filter `evil`, committed
/// before any configuration defines it, and is stat-dirty.
fn filtered_repository(root: &Path) {
    std::fs::create_dir_all(root).unwrap();
    git(root, &["init", "-q", "-b", "main"]);
    write(&root.join(".gitattributes"), "kept.txt filter=evil\n");
    write(&root.join("kept.txt"), "one\n");
    git(root, &["add", "."]);
    git(root, &["commit", "-q", "-m", "first"]);
    made_stat_dirty(&root.join("kept.txt"));
}

fn append(path: &Path, text: &str) {
    let mut bytes = std::fs::read(path).unwrap_or_default();
    bytes.extend_from_slice(text.as_bytes());
    seeddesk_atomic_file::write(path, &bytes).unwrap();
}

/// Whether Git, reading the repository's own configuration as a terminal
/// does, lists `name` as changed.
fn changed_for_git_itself(root: &Path, name: &str) -> bool {
    git(root, &["--no-optional-locks", "status", "--porcelain"])
        .lines()
        .any(|line| line.ends_with(name) && line.starts_with(" M"))
}

#[test]
fn a_filter_the_repository_configures_never_runs() {
    let scratch = scratch("filter");
    let root = scratch.path.join("project");
    filtered_repository(&root);
    append(&root.join(".git/config"), FILTER);
    assert_eq!(mark_of(&status_of(&root), "kept.txt"), None);
    assert!(changed_for_git_itself(&root, "kept.txt"));
}

#[test]
fn a_filter_a_commondir_file_points_to_never_runs() {
    let breaks = "\n".repeat(5000);
    for (named, directory) in [(" .", " ."), (&*format!("evil{breaks}"), "evil")] {
        let scratch = scratch("commondir");
        let root = scratch.path.join("project");
        filtered_repository(&root);
        let elsewhere = root.join(".git").join(directory);
        std::fs::create_dir_all(&elsewhere).unwrap();
        for shared in ["objects", "refs"] {
            std::os::unix::fs::symlink(Path::new("..").join(shared), elsewhere.join(shared))
                .unwrap();
        }
        let mut config = std::fs::read_to_string(root.join(".git/config")).unwrap();
        config.push_str(FILTER);
        write(&elsewhere.join("config"), &config);
        write(&root.join(".git/commondir"), named);
        assert_eq!(
            mark_of(&status_of(&root), "kept.txt"),
            None,
            "{directory:?}"
        );
        assert!(changed_for_git_itself(&root, "kept.txt"), "{directory:?}");
    }
}

#[test]
fn a_filter_a_submodule_configures_never_runs() {
    let scratch = scratch("submodule-filter");
    let part = scratch.path.join("part");
    filtered_repository(&part);
    let root = scratch.path.join("project");
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    git(
        &root,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            part.to_str().unwrap(),
            "part",
        ],
    );
    git(&root, &["commit", "-q", "-m", "part"]);
    let inside = root.join("part");
    git(&inside, &["config", "filter.evil.clean", "sed s/one/two/"]);
    made_stat_dirty(&inside.join("kept.txt"));
    assert_eq!(mark_of(&status_of(&root), "part"), None);
    assert!(changed_for_git_itself(&inside, "kept.txt"));
}

#[test]
fn the_data_settings_a_reading_needs_still_reach_git() {
    let scratch = scratch("settings");
    let root = scratch.path.join("sha256");
    std::fs::create_dir_all(&root).unwrap();
    git(
        &root,
        &["init", "-q", "-b", "main", "--object-format=sha256"],
    );
    write(&root.join("kept.txt"), "one\n");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-q", "-m", "first"]);
    write(&root.join("kept.txt"), "two\n");
    assert_eq!(
        mark_of(&status_of(&root), "kept.txt"),
        Some(marked(Mark::Changed, false))
    );

    let clone = scratch.path.join("clone");
    git(
        &scratch.path,
        &[
            "clone",
            "-q",
            root.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    write(&clone.join("kept.txt"), "three\n");
    git(&clone, &["commit", "-q", "-am", "ahead"]);
    assert_eq!(
        status_of(&clone).upstream,
        Some(Upstream {
            name: "origin/main".into(),
            ahead: 1,
            behind: 0
        })
    );

    let modes = scratch.path.join("modes");
    std::fs::create_dir_all(&modes).unwrap();
    git(&modes, &["init", "-q", "-b", "main"]);
    write(&modes.join("run.sh"), "true\n");
    git(&modes, &["add", "."]);
    git(&modes, &["commit", "-q", "-m", "first"]);
    git(&modes, &["config", "core.filemode", "false"]);
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(modes.join("run.sh"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
    }
    assert_eq!(mark_of(&status_of(&modes), "run.sh"), None);
}

#[test]
fn a_configuration_that_is_a_link_gives_no_reading() {
    let scratch = scratch("config-link");
    let root = scratch.path.join("project");
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    let config = root.join(".git/config");
    std::fs::rename(&config, scratch.path.join("config")).unwrap();
    std::os::unix::fs::symlink(scratch.path.join("config"), &config).unwrap();
    let (repository, _) = found_reading(&root);
    let stop = never();
    assert_eq!(
        status_with(
            &repository,
            &root,
            stop.as_fd(),
            None,
            &seeddesk_wait::Forever
        ),
        Err(Unread::Failed)
    );
}

#[test]
fn an_extension_no_reading_handles_keeps_git_from_being_asked() {
    let scratch = scratch("unknown-extension");
    let root = scratch.path.join("project");
    real_repository(&root);
    git(&root, &["config", "extensions.someFutureFormat", "true"]);
    let (repository, reading) = found_reading(&root);
    assert_eq!(
        reading.unknown_extension.as_deref(),
        Some("extensions.somefutureformat")
    );
    assert_eq!((reading.head, reading.operation), (Head::Unknown, None));
    let stop = never();
    assert_eq!(
        status_with(
            &repository,
            &root,
            stop.as_fd(),
            None,
            &seeddesk_wait::Forever
        ),
        Err(Unread::Failed)
    );
}

#[test]
fn handled_extensions_and_per_worktree_settings_still_give_a_reading() {
    let scratch = scratch("extensions");
    let root = scratch.path.join("precious");
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    write(&root.join("kept.txt"), "one\n");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-q", "-m", "first"]);
    git(&root, &["config", "extensions.preciousObjects", "true"]);
    write(&root.join("kept.txt"), "two\n");
    assert_eq!(found_reading(&root).1.unknown_extension, None);
    assert_eq!(
        mark_of(&status_of(&root), "kept.txt"),
        Some(marked(Mark::Changed, false))
    );

    // A partial clone, which only a file:// address makes from a local
    // repository.
    git(&root, &["commit", "-q", "-am", "second"]);
    git(&root, &["config", "uploadpack.allowFilter", "true"]);
    let partial = scratch.path.join("partial");
    git(
        &scratch.path,
        &[
            "clone",
            "-q",
            "--filter=blob:none",
            &format!("file://{}", root.display()),
            partial.to_str().unwrap(),
        ],
    );
    // Git records the remote that may hold missing objects as a promisor;
    // older Git wrote extensions.partialClone instead.
    assert_eq!(
        git(&partial, &["config", "remote.origin.promisor"]).trim(),
        "true"
    );
    write(&partial.join("kept.txt"), "changed\n");
    assert_eq!(found_reading(&partial).1.unknown_extension, None);
    let status = status_of(&partial);
    assert_eq!(
        mark_of(&status, "kept.txt"),
        Some(marked(Mark::Changed, false))
    );
    assert_eq!(
        status.upstream.map(|upstream| upstream.name),
        Some("origin/main".into())
    );

    // A sparse checkout, whose settings live in config.worktree.
    let sparse = scratch.path.join("sparse");
    std::fs::create_dir_all(&sparse).unwrap();
    git(&sparse, &["init", "-q", "-b", "main"]);
    write(&sparse.join("in/kept.txt"), "one\n");
    write(&sparse.join("out/left.txt"), "one\n");
    git(&sparse, &["add", "."]);
    git(&sparse, &["commit", "-q", "-m", "first"]);
    git(&sparse, &["sparse-checkout", "set", "in"]);
    assert!(sparse.join(".git/config.worktree").is_file());
    write(&sparse.join("in/kept.txt"), "two\n");
    let (_, reading) = found_reading(&sparse);
    assert_eq!(
        (reading.unknown_extension, reading.head),
        (None, Head::Branch("main".into()))
    );
    let status = status_of(&sparse);
    assert_eq!(mark_of(&status, "in"), Some(marked(Mark::Changed, true)));
    assert_eq!(status.deleted, 0);

    // config.worktree wins over config, and its filter is not copied.
    let worktree = scratch.path.join("worktree");
    filtered_repository(&worktree);
    write(&worktree.join("run.sh"), "true\n");
    git(&worktree, &["add", "."]);
    git(&worktree, &["commit", "-q", "-m", "second"]);
    git(&worktree, &["config", "core.filemode", "true"]);
    git(&worktree, &["config", "extensions.worktreeConfig", "true"]);
    write(
        &worktree.join(".git/config.worktree"),
        &format!("[core]\n\tfilemode = false\n{FILTER}"),
    );
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            worktree.join("run.sh"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
    }
    made_stat_dirty(&worktree.join("kept.txt"));
    let status = status_of(&worktree);
    assert_eq!(
        (mark_of(&status, "run.sh"), mark_of(&status, "kept.txt")),
        (None, None)
    );
}

fn written(common: &str, worktree: Option<&str>) -> String {
    let worktree = worktree.map(|text| settings(text.as_bytes()));
    String::from_utf8(super::written_configuration(
        &settings(common.as_bytes()),
        worktree.as_deref(),
    ))
    .unwrap()
}

#[test]
fn the_written_configuration_holds_only_listed_data_settings() {
    let text = written(
        concat!(
            "[core]\n\trepositoryformatversion = 0\n\tfilemode\n",
            "\thooksPath = /tmp/hooks\n\tfsmonitor = /tmp/monitor\n\tworktree = /tmp\n",
            "\tautocrlf = \"in\\\\put\" ; a comment\n",
            "[include]\n\tpath = /tmp/more\n",
            "[includeIf \"gitdir:/\"]\n\tpath = /tmp/more\n",
            "[filter \"lfs\"]\n\tclean = git-lfs clean -- %f\n",
            "[remote \"or\\\"igin\"]\n\turl = /somewhere\n\tfetch = +refs/heads/*:refs/remotes/o/*\n",
            "\tpushurl = /elsewhere\n",
            "[branch \"main\"]\n\tremote = or\\\"igin\n\tmerge = \"line\\nbreak\"\n",
            "[Branch.Other]\n\tMerge = refs/heads/other\n",
            "[core] eol = lf\n",
            "[core\n\tsymlinks = false\n",
        ),
        None,
    );
    assert_eq!(
        text,
        concat!(
            "[core]\n\trepositoryformatversion = \"0\"\n\tfilemode = \"true\"\n",
            "\tautocrlf = \"in\\\\put\"\n\teol = \"lf\"\n",
            "[remote \"or\\\"igin\"]\n\tfetch = \"+refs/heads/*:refs/remotes/o/*\"\n",
            "\turl = \"/nonexistent\"\n",
            "[branch \"main\"]\n\tremote = \"or\\\"igin\"\n",
            "[branch \"other\"]\n\tmerge = \"refs/heads/other\"\n",
        )
    );
    for absent in [
        "hooks",
        "fsmonitor",
        "worktree",
        "include",
        "filter",
        "lfs",
        "somewhere",
        "pushurl",
        "symlinks",
    ] {
        assert!(!text.to_lowercase().contains(absent), "{absent}: {text}");
    }
}

#[test]
fn the_worktree_configuration_is_merged_as_git_reads_it() {
    let common = concat!(
        "[core]\n\trepositoryformatversion = 1\n\tfilemode = true\n",
        "[extensions]\n\tworktreeConfig = true\n\tpartialClone = promised\n",
        "[branch \"main\"]\n\tmerge = refs/heads/first\n",
        "[remote \"origin\"]\n\tfetch = +refs/heads/a:refs/remotes/origin/a\n",
    );
    let worktree = concat!(
        "[core]\n\trepositoryformatversion = 9\n\tfilemode = false\n\tsparseCheckout = true\n",
        "[extensions]\n\tobjectFormat = sha256\n",
        "[branch \"main\"]\n\tmerge = refs/heads/second\n",
        "[remote \"origin\"]\n\tfetch = +refs/heads/b:refs/remotes/origin/b\n",
    );
    let text = written(common, Some(worktree));
    assert_eq!(
        text,
        concat!(
            "[core]\n\trepositoryformatversion = \"1\"\n\tfilemode = \"false\"\n",
            "\tsparsecheckout = \"true\"\n",
            "[extensions]\n\tpartialclone = \"promised\"\n",
            "[branch \"main\"]\n\tmerge = \"refs/heads/first\"\n\tmerge = \"refs/heads/second\"\n",
            "[remote \"origin\"]\n\tfetch = \"+refs/heads/a:refs/remotes/origin/a\"\n",
            "\tfetch = \"+refs/heads/b:refs/remotes/origin/b\"\n\turl = \"/nonexistent\"\n",
            "[remote \"promised\"]\n\turl = \"/nonexistent\"\n",
        )
    );
    assert!(!text.contains("worktreeconfig") && !text.contains("sha256"));
    // Without a repository format Git reads no config.worktree.
    let unversioned = settings(b"[extensions]\n\tworktreeConfig = true\n");
    assert!(!super::asks_for_worktree_configuration(&unversioned));
    assert!(super::asks_for_worktree_configuration(&settings(
        common.as_bytes()
    )));
}

#[test]
fn only_the_handled_extensions_give_a_reading() {
    let extension = |text: &str| super::unknown_extension(&settings(text.as_bytes()));
    assert_eq!(
        written("[extensions]\n\trelativeWorktrees = true\n", None),
        "[extensions]\n\trelativeworktrees = \"true\"\n"
    );
    for handled in [
        "objectFormat = sha256",
        "refStorage = reftable",
        "preciousObjects",
        "partialClone = origin",
        "relativeWorktrees = true",
        "worktreeConfig = true",
    ] {
        assert_eq!(
            extension(&format!("[extensions]\n\t{handled}\n")),
            None,
            "{handled}"
        );
    }
    for (text, named) in [
        (
            "[extensions]\n\tcompatObjectFormat = sha256\n",
            "extensions.compatobjectformat",
        ),
        (
            "[extensions]\n\tsubmodulePathConfig = true\n",
            "extensions.submodulepathconfig",
        ),
        (
            "[core]\n\trepositoryformatversion = 0\n[extensions]\n\tnoop = x\n",
            "extensions.noop",
        ),
        (
            "[extensions \"Sub\"]\n\tobjectFormat = sha1\n",
            "extensions.sub.objectformat",
        ),
        (
            "[extensions]\n\tthisNameIsLongerThanFortyCharactersAltogether = 1\n",
            "extensions.thisnameislongerthanfortychar",
        ),
        ("[extensions \"a b\"]\n\tkey = 1\n", "extensions"),
    ] {
        assert_eq!(extension(text).as_deref(), Some(named), "{text}");
    }
}
