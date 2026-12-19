//! Real children enter the production seal over repositories the test owns.
//! None of the write probes targets the source checkout or live shared state.

use super::*;
use std::fs::{self, File, OpenOptions};
use std::os::fd::AsRawFd;
use std::os::unix::fs::symlink;
use std::sync::atomic::{AtomicU64, Ordering};

const LAYOUT: &str = "SEAL_GIT_LAYOUT";
const FIXTURE: &str = "SEAL_GIT_FIXTURE";
const INHERITED: &str = "SEAL_GIT_INHERITED";
const DEPTH: &str = "SEAL_GIT_DEPTH";

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        loop {
            let path = std::env::temp_dir().join(format!(
                "seeddesk-seal-git-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("create Git fixture: {error}"),
            }
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        match fs::remove_file(self.0.with_extension("alias")) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => panic!("remove the fixture alias: {error}"),
        }
        fs::remove_dir_all(&self.0).expect("remove the owned Git fixture");
    }
}

fn git(directory: &Path, arguments: &[&OsStr]) -> String {
    let mut command = Command::new("git");
    for (name, _) in std::env::vars_os() {
        if name.as_bytes().starts_with(b"GIT_") {
            command.env_remove(name);
        }
    }
    let output = command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .current_dir(directory)
        .args([
            "-c",
            "user.name=Seal fixture",
            "-c",
            "user.email=seal@example.invalid",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(arguments)
        .output()
        .expect("run fixture Git");
    assert!(
        output.status.success(),
        "fixture Git {arguments:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("fixture Git's output")
        .trim()
        .to_owned()
}

// Ask fixture Git independently: omitting a common directory in the seal must
// not also omit it from the expected host state or the child's probes.
fn storage_directories(repository: &Path) -> Vec<PathBuf> {
    let mut directories = Vec::new();
    for option in ["--git-dir", "--git-common-dir"] {
        let path = PathBuf::from(git(
            repository,
            &[
                OsStr::new("rev-parse"),
                OsStr::new("--path-format=absolute"),
                OsStr::new(option),
            ],
        ));
        assert!(path.is_absolute(), "fixture Git must name absolute storage");
        directories.push(path.canonicalize().unwrap());
    }
    directories.sort();
    directories.dedup();
    directories
}

fn initialize(repository: &Path) {
    fs::create_dir_all(repository).unwrap();
    git(repository, &[OsStr::new("init"), OsStr::new("--quiet")]);
    seeddesk_atomic_file::write(repository.join("tracked"), "source fixture\n").unwrap();
    git(repository, &[OsStr::new("add"), OsStr::new("tracked")]);
    git(
        repository,
        &[
            OsStr::new("commit"),
            OsStr::new("--quiet"),
            OsStr::new("-m"),
            OsStr::new("fixture"),
        ],
    );
}

fn prepare(root: &Path, layout: &str) -> PathBuf {
    let repository = root.join("repository");
    match layout {
        "linked" | "marker-alias" => {
            let canonical = root.join("canonical");
            initialize(&canonical);
            git(
                &canonical,
                &[
                    OsStr::new("worktree"),
                    OsStr::new("add"),
                    OsStr::new("--quiet"),
                    OsStr::new("-b"),
                    OsStr::new("linked"),
                    repository.as_os_str(),
                ],
            );
            // Git writes an absolute gitdir; both that form and this relative
            // form have the same common storage through the private commondir.
            if layout == "linked" {
                seeddesk_atomic_file::write(
                    repository.join(".git"),
                    "gitdir: ../canonical/.git/worktrees/repository\n",
                )
                .unwrap();
            }
        }
        "separate" => {
            fs::create_dir(&repository).unwrap();
            git(
                &repository,
                &[
                    OsStr::new("init"),
                    OsStr::new("--quiet"),
                    OsStr::new("--separate-git-dir"),
                    root.join("git-storage").as_os_str(),
                ],
            );
            seeddesk_atomic_file::write(
                repository.join(".git"),
                format!("gitdir: {}\n", root.join("git-storage").display()),
            )
            .unwrap();
        }
        _ => initialize(&repository),
    }
    if layout == "marker-alias" {
        fs::rename(repository.join(".git"), root.join("git-marker")).unwrap();
        symlink("../git-marker", repository.join(".git")).unwrap();
    }
    if layout == "symlink" {
        fs::rename(repository.join(".git"), root.join("git-storage")).unwrap();
        symlink("../git-storage", repository.join(".git")).unwrap();
        fs::create_dir(root.join("external-state")).unwrap();
        symlink("../external-state", root.join("git-storage/seeddesk")).unwrap();
    }
    if layout != "absent" {
        for directory in storage_directories(&repository) {
            for group in ["proofs/repository-builds", "gate-history", "mutator"] {
                let state = directory.join("seeddesk").join(group);
                fs::create_dir_all(&state).unwrap();
                seeddesk_atomic_file::write(state.join("host-witness"), "outer repository state")
                    .unwrap();
            }
        }
    }
    repository
}

fn denied(result: io::Result<impl std::fmt::Debug>, path: &Path) {
    let error = match result {
        Ok(value) => panic!("the sealed child could write {}: {value:?}", path.display()),
        Err(error) => error,
    };
    assert_eq!(
        error.raw_os_error(),
        Some(libc::EROFS),
        "{}: {error}",
        path.display()
    );
}

fn marker_is_read_only(checkout: &Path) {
    let marker = checkout.join(".git");
    if marker.is_file() {
        // No truncation: even the deliberately broken seal only opens this
        // owned fixture marker, without changing its contents.
        denied(OpenOptions::new().write(true).open(&marker), &marker);
        let target = marker.canonicalize().unwrap();
        let error = fs::rename(&target, target.with_extension("renamed"))
            .expect_err("the sealed child must not rename its source Git marker");
        assert!(
            matches!(error.raw_os_error(), Some(libc::EBUSY) | Some(libc::EROFS)),
            "the Git marker mount must refuse rename: {error}"
        );
    }
}

fn probe(root: &Path, layout: &str) {
    let repository = root.join("repository");
    marker_is_read_only(&repository);
    let directories = storage_directories(&repository);
    for directory in directories {
        let state = directory.join("seeddesk");
        if layout == "absent" {
            denied(fs::create_dir(&state), &state);
        } else {
            assert_eq!(
                fs::read_dir(&state).unwrap().count(),
                0,
                "host state is visible in {}",
                state.display()
            );
            denied(
                seeddesk_atomic_file::write(state.join("planted-proof"), "bad"),
                &state,
            );
            denied(
                fs::create_dir_all(state.join("proofs/repository-builds")),
                &state,
            );
        }
        denied(
            seeddesk_atomic_file::write(directory.join("replacement-metadata"), "bad"),
            &directory,
        );
    }
    if layout == "symlink" {
        let state = root.join("external-state");
        assert_eq!(fs::read_dir(&state).unwrap().count(), 0);
        denied(
            seeddesk_atomic_file::write(state.join("planted-proof"), "bad"),
            &state,
        );
    }
    // The two rebound spellings of a kept checkout must inherit the same
    // submounts, rather than one carrying the original writable Git state.
    let alias = root.with_extension("alias").join("repository");
    marker_is_read_only(&alias);
    for directory in storage_directories(&alias) {
        denied(
            seeddesk_atomic_file::write(directory.join("alias-write"), "bad"),
            &directory,
        );
    }
    if layout != "separate" {
        assert!(!git(&repository, &[OsStr::new("rev-parse"), OsStr::new("HEAD")]).is_empty());
    }
    let owned = Fixture::new();
    let temporary = owned.0.join("repository");
    initialize(&temporary);
    let linked = owned.0.join("linked");
    git(
        &temporary,
        &[
            OsStr::new("worktree"),
            OsStr::new("add"),
            OsStr::new("--quiet"),
            OsStr::new("-b"),
            OsStr::new("child"),
            linked.as_os_str(),
        ],
    );
    for checkout in [&temporary, &linked] {
        let common = git(
            checkout,
            &[
                OsStr::new("rev-parse"),
                OsStr::new("--path-format=absolute"),
                OsStr::new("--git-common-dir"),
            ],
        );
        let state = Path::new(&common).join("seeddesk/mutator");
        fs::create_dir_all(&state).expect("temporary repositories keep their own writable state");
        seeddesk_atomic_file::write(state.join("fixture"), "owned by this test").unwrap();
    }
}

#[test]
fn source_git_state_is_isolated_for_every_storage_layout() {
    if is_sealed() {
        let root = PathBuf::from(std::env::var_os(FIXTURE).unwrap());
        probe(&root, &std::env::var(LAYOUT).unwrap());
        return;
    }
    admission::require_admission(
        "repository::tests::source_git_state_is_isolated_for_every_storage_layout",
    );
    for layout in [
        "canonical",
        "linked",
        "marker-alias",
        "separate",
        "symlink",
        "absent",
    ] {
        let fixture = Fixture::new();
        let repository = prepare(&fixture.0, layout);
        let marker = repository.join(".git");
        let marker_contents = marker.is_file().then(|| fs::read(&marker).unwrap());
        symlink(&fixture.0, fixture.0.with_extension("alias")).unwrap();
        let executable = std::env::current_exe().unwrap();
        let mut kept = kept_paths(&executable);
        kept.extend([fixture.0.clone(), fixture.0.with_extension("alias")]);
        let seal = Seal::plan_with_paths(&repository, &kept).unwrap();
        run_planned(
            "repository::tests::source_git_state_is_isolated_for_every_storage_layout",
            &[
                (FIXTURE, fixture.0.clone().into_os_string()),
                (LAYOUT, OsString::from(layout)),
            ],
            &executable,
            seal,
        );
        if let Some(contents) = marker_contents {
            assert_eq!(fs::read(&marker).unwrap(), contents);
        }
        for directory in storage_directories(&repository) {
            assert!(!directory.join("replacement-metadata").exists());
            assert!(!directory.join("alias-write").exists());
            let state = directory.join("seeddesk");
            if layout == "absent" {
                assert!(!state.exists());
            } else {
                for group in ["proofs/repository-builds", "gate-history", "mutator"] {
                    assert_eq!(
                        fs::read_to_string(state.join(group).join("host-witness")).unwrap(),
                        "outer repository state"
                    );
                }
                assert!(!state.join("planted-proof").exists());
            }
        }
    }
}

#[test]
fn checkouts_and_executables_below_git_state_survive_without_siblings() {
    const NAME: &str =
        "repository::tests::checkouts_and_executables_below_git_state_survive_without_siblings";
    const CHECKOUT: &str = "SEAL_GIT_CHECKOUT";
    if is_sealed() {
        let root = PathBuf::from(std::env::var_os(FIXTURE).unwrap());
        let repository = PathBuf::from(std::env::var_os(CHECKOUT).unwrap());
        let state = root.join("canonical/.git/seeddesk");
        assert_eq!(
            fs::read_to_string(repository.join("tracked")).unwrap(),
            "source fixture\n"
        );
        assert!(std::env::current_exe().unwrap().is_file());
        assert_eq!(
            fs::read_to_string(state.join("required/library/kept")).unwrap(),
            "required"
        );
        assert_eq!(
            fs::read_to_string(root.with_extension("alias").join("required/library/kept")).unwrap(),
            "required"
        );
        for hidden in [
            "proofs",
            "component-outputs",
            "hosted-runs/other",
            "hosted-runs/fixture/private",
            "required/private",
        ] {
            assert!(
                !state.join(hidden).exists(),
                "{hidden} leaked into the seal"
            );
        }
        marker_is_read_only(&repository);
        denied(fs::create_dir(state.join("planted-proof")), &state);
        assert_eq!(
            admission::check_admitted(std::env::var_os(admission::LEASE_ENV).as_deref()),
            Ok(())
        );
        eprintln!("checkout and executable below Git state are visible; sibling state is hidden");
        return;
    }
    admission::require_admission(NAME);
    for (layout, separate_executable) in [("worktree", false), ("work/checkouts/candidate", true)] {
        let fixture = Fixture::new();
        let canonical = fixture.0.join("canonical");
        initialize(&canonical);
        let state = canonical.join(".git/seeddesk");
        let run = state.join("hosted-runs/fixture");
        let repository = run.join(layout);
        fs::create_dir_all(repository.parent().unwrap()).unwrap();
        git(
            &canonical,
            &[
                OsStr::new("worktree"),
                OsStr::new("add"),
                OsStr::new("--quiet"),
                OsStr::new("--detach"),
                repository.as_os_str(),
            ],
        );
        let executable_directory = if separate_executable {
            run.join("bin")
        } else {
            repository.join("target/release/deps")
        };
        fs::create_dir_all(&executable_directory).unwrap();
        let executable = executable_directory.join("sealed-test");
        fs::copy(std::env::current_exe().unwrap(), &executable).unwrap();
        let required = state.join("required/library");
        fs::create_dir_all(&required).unwrap();
        seeddesk_atomic_file::write(required.join("kept"), "required").unwrap();
        symlink(&state, fixture.0.with_extension("alias")).unwrap();
        let hidden = [
            "proofs/repository-builds",
            "component-outputs",
            "hosted-runs/other",
            "hosted-runs/fixture/private",
            "required/private",
        ];
        for path in hidden {
            fs::create_dir_all(state.join(path)).unwrap();
            seeddesk_atomic_file::write(state.join(path).join("host-witness"), "host state")
                .unwrap();
        }
        let mut kept = kept_paths(&executable);
        // Keeping an enclosing fixture must still hide the Git state within
        // it. The required path is named only by its alias outside the state.
        kept.extend([
            fixture.0.clone(),
            repository.clone(),
            fixture.0.with_extension("alias").join("required/library"),
        ]);
        let seal = Seal::plan_with_paths(&repository, &kept).unwrap();
        run_planned(
            NAME,
            &[
                (FIXTURE, fixture.0.clone().into_os_string()),
                (CHECKOUT, repository.into_os_string()),
            ],
            &executable,
            seal,
        );
        for path in hidden {
            assert_eq!(
                fs::read_to_string(state.join(path).join("host-witness")).unwrap(),
                "host state"
            );
        }
        assert!(!state.join("planted-proof").exists());
    }
}

#[test]
fn writable_artifact_outputs_survive_git_state_protection_without_opening_source_or_git() {
    const NAME: &str =
        "repository::tests::writable_artifact_outputs_survive_git_state_protection_without_opening_source_or_git";
    const CHECKOUT: &str = "SEAL_GIT_CHECKOUT";
    const PROBE_ROOT: &str = "SEAL_GIT_PROBE_ROOT";
    if is_sealed() {
        let repository = PathBuf::from(std::env::var_os(CHECKOUT).unwrap());
        let frames = PathBuf::from(std::env::var_os(FRAME_DIRECTORY).unwrap());
        let evidence = PathBuf::from(std::env::var_os(FAILURE_EVIDENCE).unwrap());
        let coverage = PathBuf::from(std::env::var_os(COVERAGE_PROFILE).unwrap())
            .parent()
            .unwrap()
            .to_path_buf();

        seeddesk_atomic_file::write(frames.join("mutator.png"), "frame bytes")
            .expect("frame directory below nested checkout must stay writable");
        seeddesk_atomic_file::write(evidence.join("manifest.json"), "{\"schema\":1}")
            .expect("failure evidence below nested checkout must stay writable");
        seeddesk_atomic_file::write(coverage.join("sealed.profraw"), "profile bytes")
            .expect("coverage directory below nested checkout must stay writable");

        assert_eq!(
            fs::read_to_string(repository.join("tracked")).unwrap(),
            "source fixture\n"
        );
        denied(
            OpenOptions::new()
                .write(true)
                .open(repository.join("tracked")),
            &repository.join("tracked"),
        );
        denied(
            seeddesk_atomic_file::write(repository.join("untracked"), "bad"),
            &repository.join("untracked"),
        );
        denied(
            seeddesk_atomic_file::write(repository.join(".artifacts/sibling"), "bad"),
            &repository.join(".artifacts/sibling"),
        );
        marker_is_read_only(&repository);

        if let Some(root) = std::env::var_os(PROBE_ROOT) {
            let root = PathBuf::from(root);
            let common_git = root.join("canonical/.git");
            let state = common_git.join("seeddesk");
            for hidden in [
                "proofs",
                "component-outputs",
                "hosted-runs/other",
                "hosted-runs/fixture/private",
            ] {
                assert!(
                    !state.join(hidden).exists(),
                    "{hidden} leaked into the seal"
                );
            }
            denied(fs::create_dir(state.join("planted-proof")), &state);
            denied(
                seeddesk_atomic_file::write(common_git.join("replacement-metadata"), "bad"),
                &common_git,
            );
        }
        return;
    }

    admission::require_admission(NAME);
    for expose_enclosing_fixture in [false, true] {
        let fixture = Fixture::new();
        let canonical = fixture.0.join("canonical");
        initialize(&canonical);
        let state = canonical.join(".git/seeddesk");
        let run = state.join("hosted-runs/fixture");
        let repository = run.join("worktree");
        fs::create_dir_all(repository.parent().unwrap()).unwrap();
        git(
            &canonical,
            &[
                OsStr::new("worktree"),
                OsStr::new("add"),
                OsStr::new("--quiet"),
                OsStr::new("--detach"),
                repository.as_os_str(),
            ],
        );
        let hidden = [
            "proofs/repository-builds",
            "component-outputs",
            "hosted-runs/other/worktree/.artifacts/frames",
            "hosted-runs/fixture/private",
        ];
        for path in hidden {
            fs::create_dir_all(state.join(path)).unwrap();
            seeddesk_atomic_file::write(state.join(path).join("host-witness"), "host state")
                .unwrap();
        }

        let frames = repository.join(".artifacts/hosted-frames/run/mutator");
        let evidence = repository.join(".artifacts/test-jobs/runs/job/1/failure-evidence");
        let coverage = repository.join(".artifacts/feature-coverage/run/profiles");
        for directory in [&frames, &evidence, &coverage] {
            fs::create_dir_all(directory).unwrap();
        }
        let coverage_file = coverage.join("%m-%p.profraw");

        symlink(
            state.join("proofs"),
            repository.join(".artifacts/escaped-proofs"),
        )
        .unwrap();
        for rejected in [
            state.join("proofs/repository-builds"),
            state.join("hosted-runs/other/worktree/.artifacts/frames"),
            repository.clone(),
            repository.join(".artifacts"),
            repository.join(".artifacts/escaped-proofs/repository-builds"),
            repository.join(".artifacts/hosted-frames/../../tracked"),
        ] {
            let value = rejected.clone().into_os_string();
            let resolved = writable_output_paths_with(&repository, &|name| {
                (name == FRAME_DIRECTORY || name == FAILURE_EVIDENCE).then(|| value.clone())
            });
            assert!(
                resolved.is_empty(),
                "rejected path {} must not be writable: {resolved:?}",
                rejected.display()
            );
            assert!(
                Repository::plan(&repository, std::slice::from_ref(&repository), &[rejected])
                    .is_err()
            );
        }
        let trailing_slash = OsString::from(format!("{}/", coverage.display()));
        assert!(
            writable_output_paths_with(&repository, &|name| {
                (name == COVERAGE_PROFILE).then(|| trailing_slash.clone())
            })
            .is_empty(),
            "a trailing slash on LLVM_PROFILE_FILE must not widen to its parent directory"
        );

        let executable = std::env::current_exe().unwrap();
        let variable = |name: &str| match name {
            FRAME_DIRECTORY => Some(frames.clone().into_os_string()),
            FAILURE_EVIDENCE => Some(evidence.clone().into_os_string()),
            COVERAGE_PROFILE => Some(coverage_file.clone().into_os_string()),
            _ => host_variable(name),
        };
        let mut kept = kept_paths_with(&executable, &variable);
        kept.push(repository.clone());
        if expose_enclosing_fixture {
            kept.push(fixture.0.clone());
        }
        let writable = writable_output_paths_with(&repository, &variable);
        assert_eq!(writable.len(), 3, "{writable:?}");
        let seal = Seal::plan_with_paths_and_writable(&repository, &kept, &writable).unwrap();

        let mut environment = vec![
            (CHECKOUT, repository.clone().into_os_string()),
            (FRAME_DIRECTORY, frames.clone().into_os_string()),
            (FAILURE_EVIDENCE, evidence.clone().into_os_string()),
            (COVERAGE_PROFILE, coverage_file.clone().into_os_string()),
        ];
        if expose_enclosing_fixture {
            environment.push((PROBE_ROOT, fixture.0.clone().into_os_string()));
        }
        run_planned(NAME, &environment, &executable, seal);

        assert_eq!(
            fs::read_to_string(frames.join("mutator.png")).unwrap(),
            "frame bytes"
        );
        assert_eq!(
            fs::read_to_string(evidence.join("manifest.json")).unwrap(),
            "{\"schema\":1}"
        );
        assert_eq!(
            fs::read_to_string(coverage.join("sealed.profraw")).unwrap(),
            "profile bytes"
        );
        assert_eq!(
            fs::read_to_string(repository.join("tracked")).unwrap(),
            "source fixture\n"
        );
        assert!(!repository.join("untracked").exists());
        assert!(!repository.join(".artifacts/sibling").exists());
        assert!(!state.join("planted-proof").exists());
        assert!(!canonical.join(".git/replacement-metadata").exists());
        for path in hidden {
            assert_eq!(
                fs::read_to_string(state.join(path).join("host-witness")).unwrap(),
                "host state"
            );
        }
    }
}

#[test]
fn inherited_descriptors_and_the_real_worker_lease_survive_nested_seals() {
    const NAME: &str =
        "repository::tests::inherited_descriptors_and_the_real_worker_lease_survive_nested_seals";
    if !is_sealed() {
        let fixture = Fixture::new();
        let path = fixture.0.join("inherited");
        seeddesk_atomic_file::write(&path, "required inherited descriptor\n").unwrap();
        let inherited = File::open(path).unwrap();
        // Only this test's file becomes inheritable; no new host descriptor
        // is opened by the copy. The runner's descriptors remain unchanged.
        unsafe {
            let flags = libc::fcntl(inherited.as_raw_fd(), libc::F_GETFD);
            assert!(flags >= 0);
            assert_eq!(
                libc::fcntl(
                    inherited.as_raw_fd(),
                    libc::F_SETFD,
                    flags & !libc::FD_CLOEXEC
                ),
                0
            );
        }
        run_sealed(
            NAME,
            &[
                (INHERITED, inherited.as_raw_fd().to_string().into()),
                (DEPTH, "0".into()),
            ],
        );
        return;
    }
    assert_eq!(
        admission::check_admitted(std::env::var_os(admission::LEASE_ENV).as_deref()),
        Ok(())
    );
    let lease = admission::lease_file().unwrap();
    // Opening without truncation is safe even if this regression fails.
    denied(OpenOptions::new().write(true).open(&lease), &lease);
    let inherited = std::env::var(INHERITED).unwrap();
    // A description of its own, so every depth reads the file from its start.
    // descriptor-path: in-process the test reopens the descriptor it inherited
    let reopened = File::open(format!("/proc/self/fd/{inherited}")).unwrap();
    let output = Command::new("/bin/cat")
        .stdin(reopened)
        .output()
        .expect("read the inherited descriptor in a real child");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, b"required inherited descriptor\n");
    if std::env::var(DEPTH).unwrap() == "0" {
        run_sealed(NAME, &[(INHERITED, inherited.into()), (DEPTH, "1".into())]);
    }
}
