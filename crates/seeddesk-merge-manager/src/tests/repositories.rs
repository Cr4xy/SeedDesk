//! Asset repository work through the manager: proposals naming repository
//! commits, their integration, repositories-first landing under the clone's
//! maintenance lock, pushing, remote merges and conflicts — every repository
//! a temporary clone of a local bare remote, in a temporary home.

use super::*;
use seeddesk_asset_repositories::{
    configuration::{self, Configuration, RepositoryEntry, RepositoryTrust},
    holds, landing as repository_landing,
    lock::{self, LockPurpose, Wait},
    status, CloneState, Locations, RepositoryName, RepositoryStatus,
};

const NAME: &str = "our-apps";
/// Split with concat! so secret scanners do not flag this test placeholder.
const TOKEN_PREFIX: &str = concat!("gh", "p_");
const TOKEN: &str = concat!("gh", "p_", "secret0123456789");

use super::git_as_test_author as git;

#[track_caller]
fn commit(directory: &Path, path: &str, contents: &str, message: &str) -> String {
    let target = directory.join(path);
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    seeddesk_atomic_file::write(&target, contents).unwrap();
    git(directory, &["add", "--all"]);
    git(directory, &["commit", "--quiet", "-m", message]);
    head_oid(directory)
}

#[track_caller]
fn resolve_conflicting_merge(worktree: &Path, incoming: &str, files: &[(&str, &str)]) -> String {
    let merge = run_git_os(
        worktree,
        ["merge", "--no-edit", incoming].map(OsString::from),
    )
    .unwrap();
    assert!(!merge.status.success(), "the fixture conflicts");
    for (path, contents) in files {
        let target = worktree.join(path);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(target, contents).unwrap();
    }
    git(worktree, &["add", "--all"]);
    git(worktree, &["commit", "--quiet", "--no-edit"]);
    head_oid(worktree)
}

#[track_caller]
fn push_retry_due_ms() -> u64 {
    u64::try_from(PUSH_RETRY_INTERVAL.as_millis()).unwrap() + 2
}

struct UnexpectedRepairDecision {
    acceptance_paths: Vec<String>,
    broker_paths: Vec<String>,
    diff_sha256: String,
    patch_path: PathBuf,
}

#[track_caller]
fn temp_locations() -> (TempDir, Locations) {
    let home = TempDir::new().unwrap();
    let locations = Locations::under_home(home.path());
    (home, locations)
}

#[track_caller]
fn refused_network_git(locations: &Locations, clone: &Path) -> String {
    format!(
        "{:#}",
        repository_network_git(locations, clone, None).unwrap_err()
    )
}

#[track_caller]
fn init_clone_with_origin(locations: &Locations, name: &str, url: &str) -> PathBuf {
    let clone = locations.clone_directory(&RepositoryName::parse(name).unwrap());
    fs::create_dir_all(&clone).unwrap();
    git(&clone, &["init", "--quiet"]);
    git(&clone, &["remote", "add", "origin", url]);
    clone
}

/// A SeedDesk repository with its manager, and one configured app
/// repository: a bare remote, a working copy that stands for everybody else
/// pushing to it, and the clone the guardian keeps of it.
struct Fixture {
    _home: TempDir,
    _remotes: TempDir,
    repository: TempDir,
    base_oid: String,
    shared: Shared,
    locations: Locations,
    remote: PathBuf,
    elsewhere: PathBuf,
    clone: PathBuf,
    /// The commit the clone's branch stood on when the fixture was made;
    /// empty for [`Fixture::empty`]'s repository, which had none.
    app_base: String,
    chats: TempDir,
}

impl Fixture {
    /// The repository's remote holds the first apps on its branch `main`.
    #[track_caller]
    fn new(state: &str) -> Self {
        Self::with_remote(state, true)
    }

    /// The repository's remote has no commit at all, as a repository made
    /// for an app about to move out of SeedDesk has: the clone stands on its
    /// unborn branch `main`.
    #[track_caller]
    fn empty(state: &str) -> Self {
        Self::with_remote(state, false)
    }

    #[track_caller]
    fn with_remote(state: &str, seeded: bool) -> Self {
        let home = TempDir::new().unwrap();
        let locations = Locations::under_home(home.path());
        let TestManagerFixture {
            repository,
            base_oid,
            shared,
            ..
        } = TestManagerFixture::builder()
            .git_state(state)
            .validation_dir()
            .with_scratch()
            .build_with(|paths, _| {
                paths.asset_repositories = Some(locations.clone());
            });

        let remotes = TempDir::new().unwrap();
        let remote = remotes.path().join("our-apps.git");
        fs::create_dir_all(&remote).unwrap();
        git(
            &remote,
            &["init", "--quiet", "--bare", "--initial-branch=main"],
        );
        let elsewhere = remotes.path().join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        git(&elsewhere, &["init", "--quiet", "--initial-branch=main"]);
        git(
            &elsewhere,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        if seeded {
            commit(
                &elsewhere,
                "sketchpad/seeddesk-app.toml",
                "id = \"sketchpad\"\n",
                "sketchpad",
            );
            commit(
                &elsewhere,
                "sketchpad/src/main.rs",
                "fn main() {}\n",
                "sketchpad main",
            );
            git(&elsewhere, &["push", "--quiet", "origin", "main"]);
        }

        fs::create_dir_all(locations.configuration_directory()).unwrap();
        seeddesk_atomic_file::write(
            locations.configuration(),
            configuration::render(&Configuration {
                repositories: vec![RepositoryEntry {
                    name: RepositoryName::parse(NAME).unwrap(),
                    url: remote.display().to_string(),
                    branch: None,
                    trust: RepositoryTrust::CoDev,
                    approved_commit: None,
                }],
            }),
        )
        .unwrap();
        let clone = locations.clone_directory(&RepositoryName::parse(NAME).unwrap());
        fs::create_dir_all(locations.store()).unwrap();
        git(
            locations.store(),
            &[
                "clone",
                "--quiet",
                remote.to_str().unwrap(),
                clone.to_str().unwrap(),
            ],
        );
        let clone = fs::canonicalize(&clone).unwrap();
        let app_base = if seeded {
            head_oid(&clone)
        } else {
            // Whatever the remote's own HEAD said, the clone keeps the branch
            // the repository will have, as the guardian's keeper does.
            git(&clone, &["symbolic-ref", "HEAD", "refs/heads/main"]);
            String::new()
        };
        status::update(&locations, |status| {
            status.repositories.insert(
                RepositoryName::parse(NAME).unwrap(),
                RepositoryStatus::new(&remote.display().to_string(), CloneState::Ready, 1),
            );
        })
        .unwrap();

        let fixture = Self {
            _home: home,
            _remotes: remotes,
            repository,
            base_oid,
            shared,
            locations,
            remote,
            elsewhere,
            clone,
            app_base,
            chats: TempDir::new().unwrap(),
        };
        // SeedDesk's own remote, which its push worker only pretends to
        // reach, is the person's fork; they turned pushing on.
        git(
            fixture.repository.path(),
            &[
                "remote",
                "add",
                "origin",
                fixture
                    ._remotes
                    .path()
                    .join("SeedDesk.git")
                    .to_str()
                    .unwrap(),
            ],
        );
        write_push_landed_work(&fixture.shared, true);
        // The daemon's push worker sends canonical as soon as it starts.
        fixture.push_seeddesk(true);
        fixture
    }

    fn name(&self) -> RepositoryName {
        RepositoryName::parse(NAME).unwrap()
    }

    /// A chat's SeedDesk worktree at canonical, as an app-only chat's gate
    /// checkout stands.
    fn seeddesk_worktree(&self, chat: &str) -> PathBuf {
        let path = self.chats.path().join(format!("{chat}-SeedDesk"));
        add_worktree(self.repository.path(), &path, &self.base_oid);
        fs::canonicalize(path).unwrap()
    }

    fn repository_worktree(&self, chat: &str, start: &str) -> PathBuf {
        let path = self.chats.path().join(format!("{chat}-{NAME}"));
        add_branch_worktree(&self.clone, &path, &format!("mutator/{chat}/chat-1"), start);
        fs::canonicalize(path).unwrap()
    }

    fn orphan_worktree(&self, chat: &str) -> PathBuf {
        let path = self.chats.path().join(format!("{chat}-{NAME}"));
        git(
            &self.clone,
            &[
                "worktree",
                "add",
                "--quiet",
                "--orphan",
                "-b",
                &format!("mutator/{chat}/chat-1"),
                path.to_str().unwrap(),
            ],
        );
        fs::canonicalize(path).unwrap()
    }

    /// Submit and approve, without a preview, the chat's commits in the app
    /// repository, with its SeedDesk side standing at canonical.
    #[track_caller]
    fn propose(&self, chat: &str, seeddesk: &Path, worktree: &Path, base: Option<&str>) -> String {
        let commit_oid = head_oid(worktree);
        let seeddesk_commit = head_oid(seeddesk);
        let repositories = [ProposalRepository {
            name: NAME.to_owned(),
            worktree: worktree.to_path_buf(),
            base_oid: base.map(ToOwned::to_owned),
            commit_oid,
        }];
        let (proposal_id, _, _) = submit_proposal(
            &self.shared,
            ProposalSubmission {
                repositories: &repositories,
                ..test_submission(
                    &format!("mutator/{chat}/chat-1"),
                    "asset repository work",
                    seeddesk,
                    &self.base_oid,
                    &seeddesk_commit,
                )
            },
        )
        .unwrap();
        let proposal_id = proposal_id.unwrap();
        approve_unreviewed_proposal(&self.shared, &proposal_id, &seeddesk_commit).unwrap();
        proposal_id
    }

    #[track_caller]
    fn propose_app_commit(
        &self,
        chat: &str,
        path: &str,
        contents: &str,
        message: &str,
    ) -> (String, String) {
        let seeddesk = self.seeddesk_worktree(chat);
        let worktree = self.repository_worktree(chat, &self.app_base);
        let app_commit = commit(&worktree, path, contents, message);
        let proposal_id = self.propose(chat, &seeddesk, &worktree, Some(&self.app_base));
        (proposal_id, app_commit)
    }

    #[track_caller]
    fn propose_combined_commit(
        &self,
        chat: &str,
        seeddesk_change: (&str, &str, &str),
        app_change: (&str, &str, &str),
    ) -> (String, String, String) {
        let seeddesk = self.seeddesk_worktree(chat);
        let seeddesk_commit = commit(
            &seeddesk,
            seeddesk_change.0,
            seeddesk_change.1,
            seeddesk_change.2,
        );
        let worktree = self.repository_worktree(chat, &self.app_base);
        let app_commit = commit(&worktree, app_change.0, app_change.1, app_change.2);
        let proposal_id = self.propose(chat, &seeddesk, &worktree, Some(&self.app_base));
        (proposal_id, seeddesk_commit, app_commit)
    }

    #[track_caller]
    fn stage_remote_conflict(&self, chat: &str, ours: &str, theirs: &str) -> (String, String) {
        self.propose_app_commit(chat, "sketchpad/src/main.rs", ours, chat);
        self.integrate_next();
        let before = self.integration().unwrap().oid.unwrap();
        let upstream = self.remote_gains("sketchpad/src/main.rs", theirs);
        enable_every_repair_provider(&self.shared);
        (before, upstream)
    }

    #[track_caller]
    fn register_repository_repair(
        &self,
        operation_id: &str,
        chat: &str,
        before: &str,
    ) -> (String, PathBuf) {
        let seeddesk = self.seeddesk_worktree(chat);
        let worktree = self.repository_worktree(chat, before);
        let chat_id = format!("mutator/{chat}/chat-1");
        register_repair_chat_with_repositories(
            &self.shared,
            operation_id,
            &chat_id,
            &seeddesk,
            &self.base_oid,
            &[RepositoryWorktree {
                name: NAME.to_owned(),
                worktree: worktree.clone(),
            }],
        )
        .unwrap();
        (chat_id, worktree)
    }

    #[track_caller]
    fn accept_repository_repair(&self, operation_id: &str, chat_id: &str, oid: &str) {
        accept_repair_chat_with_repositories(
            &self.shared,
            operation_id,
            chat_id,
            &self.base_oid,
            &[RepositoryCommit {
                name: NAME.to_owned(),
                oid: oid.to_owned(),
            }],
        )
        .unwrap();
    }

    #[track_caller]
    fn state(&self) -> std::sync::MutexGuard<'_, RuntimeState> {
        self.shared.lock_state().unwrap()
    }

    fn integration(&self) -> Option<RepositoryIntegration> {
        repository_integration(&self.state().persistent, NAME).cloned()
    }

    fn integration_oid(&self) -> Option<String> {
        self.state().persistent.integration.oid.clone()
    }

    fn proposal_status(&self, proposal_id: &str) -> ProposalStatus {
        proposal_status(&self.shared, proposal_id)
    }

    #[track_caller]
    fn proposal_repositories(&self, proposal_id: &str) -> Vec<ProposalRepository> {
        self.state()
            .persistent
            .proposals
            .iter()
            .find(|proposal| proposal.proposal_id == proposal_id)
            .unwrap()
            .repositories
            .clone()
    }

    #[track_caller]
    fn integrate_next(&self) -> ProposalIntegrationProgress {
        integrate_next_proposal(&self.shared).unwrap()
    }

    #[track_caller]
    fn sync(&self) -> CanonicalSynchronizationProgress {
        synchronize_repositories(&self.shared).unwrap()
    }

    #[track_caller]
    fn maintain(&self) {
        maintain_repositories(&self.shared).unwrap();
    }

    #[track_caller]
    fn acquire_clone_lock(&self) -> lock::HeldLock {
        lock::acquire(
            &lock::clone_lock(&self.locations, &self.name()),
            LockPurpose::CloneMaintenance,
            Wait::Yes,
        )
        .unwrap()
        .unwrap()
    }

    /// What a passing gate of the current integration records.
    fn validate(&self) {
        let mut state = self.state();
        let oid = state.persistent.integration.oid.clone();
        state.persistent.integration.validated_oid = oid;
        let integrations = state.persistent.integration.repositories.clone();
        mark_repositories_validated(&mut state.persistent, &integrations);
    }

    fn land(&self) -> LandingProgress {
        let observation = inspect_canonical(self.repository.path()).unwrap();
        land_if_ready(&self.shared, &observation).unwrap()
    }

    /// Moves canonical's branch onto the SeedDesk commit recorded by the repository's landing.
    /// `land` lands the repositories; real canonical landing builds and publishes its runtime
    /// first.
    fn land_seeddesk(&self) {
        let seeddesk = self.state().persistent.repository_pushes_follow[NAME].clone();
        git(
            self.repository.path(),
            &["merge", "--ff-only", "--quiet", &seeddesk],
        );
    }

    /// SeedDesk's own push worker sends canonical's branch as it stands now:
    /// successfully, or failing as a checkout without push rights does.
    fn push_seeddesk(&self, succeeds: bool) {
        let mut push = crate::canonical_push::PushState::load(&self.shared).unwrap();
        push.push_with(&self.shared, 1, |_, arguments| {
            assert_eq!(arguments[0], "push");
            Ok(if succeeds {
                succeeded_git_output()
            } else {
                failed_git_output("remote: Permission denied")
            })
        })
        .unwrap();
    }

    #[track_caller]
    fn canonical_head(&self) -> String {
        head_oid(self.repository.path())
    }

    #[track_caller]
    fn scratch_head(&self) -> String {
        head_oid(&self.shared.paths.scratch_worktree)
    }

    #[track_caller]
    fn clone_head(&self) -> String {
        head_oid(&self.clone)
    }

    #[track_caller]
    fn remote_head(&self) -> String {
        ref_oid(&self.remote, "main")
    }

    #[track_caller]
    fn assert_nothing_landed(&self) {
        assert!(matches!(self.land(), LandingProgress::NotNeeded));
        assert_eq!(self.clone_head(), self.app_base);
        assert_eq!(self.remote_head(), self.app_base);
    }

    #[track_caller]
    fn assert_integration_retired(&self) {
        assert_eq!(self.integration(), None);
        assert!(!self.landing_held());
        assert!(!repository_worktree_path(&self.shared, NAME).exists());
    }

    #[track_caller]
    fn expect_unexpected_repair_decision(&self, context: &str) -> UnexpectedRepairDecision {
        let state = self.state();
        let ManagerPhase::AwaitingUnexpectedRepairDecision {
            acceptance_paths,
            broker_paths,
            diff_sha256,
            patch_path,
            ..
        } = &state.persistent.phase
        else {
            panic!("{context}: found {:?}", state.persistent.phase);
        };
        UnexpectedRepairDecision {
            acceptance_paths: acceptance_paths.clone(),
            broker_paths: broker_paths.clone(),
            diff_sha256: diff_sha256.clone(),
            patch_path: patch_path.clone(),
        }
    }

    fn landing_held(&self) -> bool {
        let holder = repository_landing::landing_holder(&repository_key(&self.shared));
        holds::holds(&self.locations, &self.name())
            .unwrap()
            .iter()
            .any(|hold| {
                hold.record.as_ref().is_some_and(|record| {
                    record.kind == holds::HoldKind::Landing && record.holder == holder
                })
            })
    }

    fn push_report(&self) -> Option<status::Report> {
        status::read(&self.locations)
            .unwrap()
            .repositories
            .get(&self.name())
            .and_then(|repository| {
                repository
                    .reports
                    .get(repository_landing::PUSH_REPORT)
                    .cloned()
            })
    }

    fn remote_gains(&self, path: &str, contents: &str) -> String {
        let oid = commit(&self.elsewhere, path, contents, "work from elsewhere");
        git(&self.elsewhere, &["push", "--quiet", "origin", "main"]);
        git(&self.clone, &["fetch", "--quiet", "origin"]);
        oid
    }
}

#[test]
fn a_proposal_lands_in_its_repository_first_under_the_clone_lock_and_is_pushed() {
    let fixture = Fixture::new("repositories-first");
    let (proposal_id, _seeddesk_commit, app_commit) = fixture.propose_combined_commit(
        "a1",
        (
            "src/notepad.rs",
            "// application, changed\n",
            "SeedDesk side",
        ),
        (
            "sketchpad/src/main.rs",
            "fn main() { println!(\"moved\"); }\n",
            "repository side",
        ),
    );
    assert!(matches!(
        fixture.integrate_next(),
        ProposalIntegrationProgress::Progressed
    ));
    assert!(matches!(
        fixture.proposal_status(&proposal_id),
        ProposalStatus::Integrated { .. }
    ));
    let integration = fixture.integration().unwrap();
    assert_eq!(
        integration.base_oid.as_deref(),
        Some(fixture.app_base.as_str())
    );
    assert_eq!(integration.oid.as_deref(), Some(app_commit.as_str()));
    assert_eq!(
        ref_oid(&fixture.clone, &integration.reference),
        app_commit,
        "the repository's integration commit is published in its clone"
    );
    assert!(fixture.landing_held(), "integrating work holds the clone");

    assert!(matches!(fixture.land(), LandingProgress::NotNeeded));
    fixture.validate();

    // Whoever holds the clone's maintenance lock keeps the landing waiting,
    // and canonical waits with it.
    let held = fixture.acquire_clone_lock();
    assert!(matches!(fixture.land(), LandingProgress::Halted));
    assert_eq!(fixture.clone_head(), fixture.app_base);
    assert_eq!(fixture.canonical_head(), fixture.base_oid);
    drop(held);

    // A dirty canonical checkout stops SeedDesk's landing, never the
    // repository's, which comes first.
    seeddesk_atomic_file::write(fixture.repository.path().join("untracked.txt"), "x\n").unwrap();
    assert!(matches!(fixture.land(), LandingProgress::Halted));
    assert_eq!(
        fixture.clone_head(),
        app_commit,
        "the repository landed first"
    );
    assert_eq!(
        fixture.canonical_head(),
        fixture.base_oid,
        "canonical waits for its own checkout"
    );
    let integration = fixture.integration().unwrap();
    assert_eq!(integration.base_oid.as_deref(), Some(app_commit.as_str()));
    assert_eq!(
        integration.unpushed_oid.as_deref(),
        Some(app_commit.as_str())
    );
    assert!(matches!(
        fixture.proposal_status(&proposal_id),
        ProposalStatus::Integrated { .. }
    ));
    // The builder of repository apps reads that landing from the manager's
    // state: the commit the clone moved to and the SeedDesk commit, about to
    // land, it was validated with, which it builds that commit against.
    let landings = || {
        seeddesk_workflow::repository_landings::parse(
            &fs::read(&fixture.shared.paths.state_path).unwrap(),
        )
        .unwrap()
    };
    let integration_oid = fixture.integration_oid().unwrap();
    assert_eq!(
        landings(),
        seeddesk_workflow::repository_landings::RepositoryLandings {
            repositories: BTreeMap::from([(
                NAME.to_owned(),
                seeddesk_workflow::repository_landings::RepositoryLanding {
                    commit: app_commit.clone(),
                    seeddesk: integration_oid.clone(),
                }
            )]),
            seeddesk_integration: Some(integration_oid),
        }
    );

    // What landed waits for the SeedDesk it was validated with: an app
    // repository's own automation builds against SeedDesk's published branch
    // the moment the repository's push arrives.
    fixture.maintain();
    assert_eq!(fixture.remote_head(), fixture.app_base);
    fixture.push_seeddesk(true);
    fixture.maintain();
    assert_eq!(
        fixture.remote_head(),
        fixture.app_base,
        "SeedDesk's remote has only the branch from before its landing"
    );

    fixture.land_seeddesk();
    fixture.maintain();
    assert_eq!(fixture.remote_head(), fixture.app_base);

    fixture.push_seeddesk(true);
    fixture.maintain();
    assert_eq!(fixture.remote_head(), app_commit);
    assert!(fixture.push_report().is_some_and(|report| !report.failed));
    assert_eq!(fixture.integration().unwrap().unpushed_oid, None);
    assert!(fixture
        .state()
        .persistent
        .repository_pushes_follow
        .is_empty());
    assert!(
        landings().repositories.is_empty(),
        "pushed work waits for nothing"
    );
}

#[test]
fn landed_work_is_pushed_when_seeddesk_cannot_push_or_its_commit_will_not_land() {
    // A checkout without push rights to SeedDesk still pushes its apps once
    // SeedDesk landed and its push failed.
    let (fixture, landed) = landed_awaiting_seeddesk("seeddesk-push-refused");
    fixture.push_seeddesk(false);
    fixture.maintain();
    assert_eq!(
        fixture.remote_head(),
        fixture.app_base,
        "the failed push sent a SeedDesk from before the landing"
    );
    fixture.land_seeddesk();
    fixture.push_seeddesk(false);
    fixture.maintain();
    assert_eq!(fixture.remote_head(), landed);

    // Work recorded against a SeedDesk commit neither canonical nor the
    // integration holds any longer goes out at once.
    let (fixture, landed) = landed_awaiting_seeddesk("seeddesk-abandoned");
    let seeddesk = fixture.seeddesk_worktree("abandoned");
    let abandoned = commit(&seeddesk, "abandoned.txt", "abandoned\n", "abandoned");
    fixture
        .state()
        .persistent
        .repository_pushes_follow
        .insert(NAME.to_owned(), abandoned);
    fixture.maintain();
    assert_eq!(fixture.remote_head(), landed);
}

/// A landing's gate builds changed asset-repository app payloads beside the runtime so the builder
/// installs the landed pair without compiling.
/// Nothing is built beside a documentation landing, which hands no runtime over.
#[test]
fn a_landings_gate_builds_the_repository_apps_its_integration_changes() {
    let fixture = Fixture::new("landing-hand-over");
    fixture.propose_combined_commit(
        "h1",
        (
            "src/notepad.rs",
            "// application, changed\n",
            "SeedDesk side",
        ),
        (
            "sketchpad/src/main.rs",
            "fn main() { /* h1 */ }\n",
            "repository side",
        ),
    );
    fixture.integrate_next();
    let integrations = fixture.state().persistent.integration.repositories.clone();
    let repositories = ValidationRepositories::prepare(&fixture.shared.paths, &integrations);
    let paths = integration_changed_paths(&fixture.shared, &integrations).unwrap();
    prepare_repository_worktrees(&fixture.shared, &integrations).unwrap();
    let apps = changed_repository_apps(&fixture.shared, &repositories, &paths).unwrap();
    assert_eq!(apps, ["sketchpad"]);
    assert!(
        changed_repository_apps(&fixture.shared, &repositories, &[])
            .unwrap()
            .is_empty(),
        "SeedDesk's own work changes no repository app's own files"
    );

    let told = |preview: PreviewScope| {
        let mut command = Command::new("true");
        LandingHandOver {
            preview,
            repository_apps: apps.clone(),
        }
        .configure(&mut command);
        command_env_map(&command)
    };
    assert_eq!(
        told(PreviewScope::Bundle),
        BTreeMap::from([
            (
                seeddesk_core::gate_history::GATE_HAND_OVER_ENV.to_owned(),
                Some("runtime".to_owned())
            ),
            (
                seeddesk_core::gate_history::GATE_HAND_OVER_REPOSITORY_APPS_ENV.to_owned(),
                Some("sketchpad".to_owned())
            ),
        ])
    );
    assert_eq!(
        told(PreviewScope::Documentation),
        BTreeMap::from([(
            seeddesk_core::gate_history::GATE_HAND_OVER_ENV.to_owned(),
            Some("none".to_owned())
        )])
    );
}

#[test]
fn with_seeddesk_push_off_asset_work_follows_the_setting_alone() {
    // SeedDesk's origin is the official repository, so SeedDesk's own push
    // never comes: what landed beside it goes out without waiting for it.
    let (fixture, landed) = landed_awaiting_seeddesk("seeddesk-official");
    git(
        fixture.repository.path(),
        &[
            "remote",
            "set-url",
            "origin",
            "git@github.com:SeedDesk/SeedDesk.git",
        ],
    );
    fixture.maintain();
    assert_eq!(fixture.remote_head(), landed);
    assert_eq!(
        fixture.integration().unwrap().unpushed_oid,
        None,
        "nothing is left to push"
    );

    // With the setting off, SeedDesk's push is off as well, and what landed
    // is neither held for it nor pushed, and is not tried again.
    let (fixture, landed) = landed_awaiting_seeddesk("setting-off");
    write_push_landed_work(&fixture.shared, false);
    let later = u64::try_from(PUSH_RETRY_INTERVAL.as_millis()).unwrap() * 3;
    for now in [1, later] {
        push_landed_repositories_with(
            &fixture.shared,
            |_, _, _| panic!("nothing is pushed while the setting is off"),
            || now,
        )
        .unwrap();
    }
    fixture.maintain();
    assert_eq!(fixture.remote_head(), fixture.app_base);
    assert!(fixture.push_report().is_none());
    assert_eq!(
        fixture.integration().unwrap().unpushed_oid.as_deref(),
        Some(landed.as_str()),
        "the proposal is still on its way, so its integration stays"
    );
    // Once the proposal has landed, its integration does not wait for a
    // push that is off.
    {
        let mut state = fixture.state();
        for proposal in &mut state.persistent.proposals {
            proposal.status = ProposalStatus::Landed {
                canonical_oid: fixture.base_oid.clone(),
            };
        }
    }
    retire_idle_repository_integrations(&fixture.shared).unwrap();
    fixture.assert_integration_retired();
    assert_eq!(fixture.remote_head(), fixture.app_base);
    assert!(fixture
        .state()
        .persistent
        .repository_pushes_follow
        .is_empty());
}

fn landed_awaiting_seeddesk(label: &str) -> (Fixture, String) {
    let fixture = Fixture::new(label);
    let (_, _, landed) = fixture.propose_combined_commit(
        label,
        (
            "src/notepad.rs",
            "// application, changed\n",
            "SeedDesk side",
        ),
        ("notes.txt", "landed\n", "repository side"),
    );
    fixture.integrate_next();
    fixture.validate();
    assert!(matches!(fixture.land(), LandingProgress::Progressed));
    fixture.maintain();
    assert_eq!(
        fixture.remote_head(),
        fixture.app_base,
        "{label}: held for SeedDesk"
    );
    (fixture, landed)
}

#[track_caller]
fn integration_awaiting_repository_gate(state: &str) -> Fixture {
    let fixture = Fixture::new(state);
    fixture.propose_app_commit(
        "gate",
        "sketchpad/src/main.rs",
        "fn main() { println!(\"changed\"); }\n",
        "app work",
    );
    assert!(matches!(
        fixture.integrate_next(),
        ProposalIntegrationProgress::Progressed
    ));
    fixture
}

#[test]
fn repository_work_waits_and_retries_when_its_gate_hold_cannot_be_created() {
    let fixture = integration_awaiting_repository_gate("gate-hold-unavailable");
    // A directory where the hold lock's file belongs makes acquisition fail
    // deterministically, without changing permissions or racing another holder.
    let hold_lock = lock::holds_lock(&fixture.locations, &fixture.name());
    fs::remove_file(&hold_lock).unwrap();
    fs::create_dir(&hold_lock).unwrap();
    for _ in 0..2 {
        assert!(matches!(
            validate_if_needed(&fixture.shared).unwrap(),
            ValidationProgress::Waiting
        ));
        let state = fixture.state();
        assert!(matches!(&state.persistent.phase,
            ManagerPhase::WaitingForRetryableOperation {
                operation: RetryableOperationKind::ValidateCandidate, reason, ..
            } if reason.contains("could not be held")));
        assert_eq!(state.persistent.validation_attempt, 0);
        assert_eq!(state.persistent.integration.validated_oid, None);
        assert_eq!(
            state.persistent.integration.repositories[0].validated_oid,
            None
        );
    }
    fixture.assert_nothing_landed();

    fs::remove_dir(&hold_lock).unwrap();
    let integration = fixture.integration().unwrap();
    let repositories =
        ValidationRepositories::prepare(&fixture.shared.paths, std::slice::from_ref(&integration));
    repositories
        .require_integrations_held(std::slice::from_ref(&integration))
        .unwrap();
    let checkouts = repositories.checkouts();
    assert_eq!(checkouts.len(), 1);
    assert_eq!(checkouts[0].name, NAME);
    assert_eq!(checkouts[0].checkout, integration.worktree);
}

#[test]
fn an_unwritten_repository_list_is_a_validation_prerequisite_and_never_a_pass() {
    let fixture = integration_awaiting_repository_gate("gate-input-unavailable");
    for attempt in 1..=2 {
        let host_input = fixture.shared.paths.validation_directory.join(format!(
            "{}-{attempt}-app-repositories.json",
            fixture.base_oid,
        ));
        fs::create_dir(&host_input).unwrap();
        assert!(matches!(
            validate_if_needed(&fixture.shared).unwrap(),
            ValidationProgress::Waiting
        ));
        let state = fixture.state();
        assert!(matches!(&state.persistent.phase,
            ManagerPhase::WaitingForValidationPrerequisite { reason, .. }
                if reason.contains("asset repository list could not be written")));
        let record = state.persistent.integration.validation.as_ref().unwrap();
        assert_eq!(record.attempt, attempt);
        assert!(record.completed_unix_ms.is_some());
        assert_eq!(record.success, None);
        assert_eq!(state.persistent.integration.validated_oid, None);
        assert_eq!(
            state.persistent.integration.repositories[0].validated_oid,
            None
        );
        drop(state);
        fs::remove_dir(&host_input).unwrap();
    }
    fixture.assert_nothing_landed();

    let integration = fixture.integration().unwrap();
    let mut repositories =
        ValidationRepositories::prepare(&fixture.shared.paths, std::slice::from_ref(&integration));
    repositories
        .require_integrations_held(std::slice::from_ref(&integration))
        .unwrap();
    let input = fixture
        .shared
        .paths
        .validation_directory
        .join("recovered-asset-repositories.json");
    repositories.write_host_input(&input).unwrap();
    let written = seeddesk_asset_repositories::HostInput::parse(&fs::read(input).unwrap()).unwrap();
    assert_eq!(written.repositories[0].checkout, integration.worktree);
    assert_eq!(written.repositories[0].base, integration.base_oid);
    assert!(holds::holds(&fixture.locations, &fixture.name())
        .unwrap()
        .iter()
        .any(|hold| hold
            .record
            .as_ref()
            .is_some_and(|record| record.kind == holds::HoldKind::Gate)));
}

/// Cross-repo proposals merge and record in one transaction: a SeedDesk merge that finished before
/// its repositories is rolled back and retried,
/// whereas one recorded whole is confirmed and left as recorded on the next pass.
#[test]
fn the_next_pass_keeps_a_recorded_merge_with_repository_work() {
    let fixture = Fixture::new("recorded-merge");
    let (proposal_id, seeddesk_commit, app_commit) = fixture.propose_combined_commit(
        "p1",
        (
            "src/notepad.rs",
            "// application, moved out\n",
            "SeedDesk side",
        ),
        ("notepad/src/main.rs", "fn main() {}\n", "repository side"),
    );
    let scratch = fixture.shared.paths.scratch_worktree.clone();

    // The SeedDesk merge finished, and the manager stopped before it merged
    // and recorded the repository's part.
    {
        let mut state = fixture.state();
        find_proposal_mut(&mut state.persistent.proposals, &proposal_id)
            .unwrap()
            .status = ProposalStatus::Integrating;
        state.persistent.phase = ManagerPhase::MergingProposal {
            proposal_id: proposal_id.clone(),
            into_oid: fixture.base_oid.clone(),
        };
    }
    git(&scratch, &["merge", "--quiet", "--ff", &seeddesk_commit]);
    recover_interrupted_git_transaction(&fixture.shared).unwrap();
    assert_eq!(fixture.scratch_head(), fixture.base_oid);
    assert_eq!(
        fixture.proposal_status(&proposal_id),
        ProposalStatus::Queued
    );
    assert_eq!(fixture.integration(), None);
    assert_eq!(fixture.state().persistent.phase, ManagerPhase::Idle);

    assert!(matches!(
        fixture.integrate_next(),
        ProposalIntegrationProgress::Progressed
    ));
    let integrated = fixture.scratch_head();
    assert_eq!(integrated, seeddesk_commit);
    assert!(durable_git_recovery_needed(&fixture.state().persistent));
    recover_interrupted_git_transaction(&fixture.shared).unwrap();
    {
        let state = fixture.state();
        assert_eq!(state.persistent.phase, ManagerPhase::Idle);
        assert_eq!(
            state.persistent.integration.oid.as_deref(),
            Some(integrated.as_str())
        );
    }
    assert_eq!(fixture.scratch_head(), integrated);
    verify_scratch_identity(&fixture.shared).unwrap();
    assert_eq!(
        fixture.integration().unwrap().oid.as_deref(),
        Some(app_commit.as_str())
    );
    assert_eq!(
        fixture.proposal_status(&proposal_id),
        ProposalStatus::Integrated {
            integration_oid: integrated
        }
    );
}

#[test]
fn a_repository_only_proposal_lands_without_moving_canonical() {
    let fixture = Fixture::new("repository-only");
    let (proposal_id, app_commit) = fixture.propose_app_commit(
        "b1",
        "sketchpad/src/main.rs",
        "fn main() { println!(\"repository only\"); }\n",
        "repository only",
    );
    fixture.integrate_next();
    assert_eq!(
        fixture.integration_oid().as_deref(),
        Some(fixture.base_oid.as_str()),
        "SeedDesk's integration is unchanged"
    );
    let (work, validated) = validated_repository_work(&fixture.state().persistent);
    assert!(work && !validated, "the repository's work needs its gate");
    fixture.validate();
    assert!(matches!(fixture.land(), LandingProgress::Progressed));
    assert_eq!(fixture.clone_head(), app_commit);
    assert_eq!(fixture.canonical_head(), fixture.base_oid);
    assert_eq!(
        fixture.proposal_status(&proposal_id),
        ProposalStatus::Landed {
            canonical_oid: fixture.base_oid.clone()
        }
    );

    fixture.maintain();
    assert_eq!(fixture.remote_head(), app_commit);
    fixture.assert_integration_retired();
}

#[test]
fn repository_only_completion_recovers_after_the_last_intent_was_settled() {
    let fixture = Fixture::new("repository-only-recovery");
    let (proposal_id, app_commit) = fixture.propose_app_commit(
        "recovery",
        "sketchpad/src/main.rs",
        "fn main() { /* recovery */ }\n",
        "repository repair",
    );
    fixture.integrate_next();
    fixture.validate();
    // Crash boundary: the clone fast-forward and its settlement are durable,
    // but no proposal status event was recorded yet.
    land_repositories(&fixture.shared, &fixture.base_oid).unwrap();
    assert_eq!(fixture.clone_head(), app_commit);
    {
        let state = fixture.state();
        assert!(!repository_landing_ready(&state.persistent));
        assert!(validated_integration_checkpoint(&state.persistent)
            .unwrap()
            .is_none());
        assert!(repository_only_completion_ready(
            &state.persistent,
            &fixture.base_oid
        ));
        let assert_incomplete = |mutate: fn(&mut PersistentState, &str)| {
            let mut incomplete = state.persistent.clone();
            mutate(&mut incomplete, &fixture.app_base);
            assert!(!repository_only_completion_ready(
                &incomplete,
                &fixture.base_oid
            ));
        };
        assert_incomplete(|s, _| s.integration.validated_oid = None);
        assert_incomplete(|s, _| s.integration.repositories[0].validated_oid = None);
        assert_incomplete(|s, base| s.integration.repositories[0].base_oid = Some(base.to_owned()));
        assert_incomplete(|s, _| s.integration.repositories.clear());
        assert!(!repository_only_completion_ready(
            &state.persistent,
            &"f".repeat(40)
        ));
    }
    assert!(matches!(fixture.land(), LandingProgress::Progressed));
    assert_eq!(
        fixture.proposal_status(&proposal_id),
        ProposalStatus::Landed {
            canonical_oid: fixture.base_oid.clone()
        }
    );
    assert!(!finish_repository_landing(&fixture.shared, &fixture.base_oid).unwrap());
}

#[test]
fn a_timed_out_push_and_fetch_keep_the_cooldown_and_do_not_starve_the_next_repository() {
    let fixture = Fixture::new("timed-out-push");
    let second_name = RepositoryName::parse("other-apps").unwrap();
    let second_clone = fixture.locations.clone_directory(&second_name);
    git(
        fixture.locations.store(),
        &[
            "clone",
            "--quiet",
            fixture.remote.to_str().unwrap(),
            second_clone.to_str().unwrap(),
        ],
    );
    status::update(&fixture.locations, |status| {
        status.repositories.insert(
            second_name.clone(),
            RepositoryStatus::new(&fixture.remote.display().to_string(), CloneState::Ready, 1),
        );
    })
    .unwrap();
    {
        let mut state = fixture.state();
        state.persistent.integration.repositories = [NAME, second_name.as_str()]
            .into_iter()
            .map(|name| RepositoryIntegration {
                name: name.to_owned(),
                branch: "main".to_owned(),
                reference: repository_landing::integration_reference(&repository_key(
                    &fixture.shared,
                )),
                worktree: repository_worktree_path(&fixture.shared, name),
                base_oid: Some(fixture.app_base.clone()),
                oid: Some(fixture.app_base.clone()),
                validated_oid: Some(fixture.app_base.clone()),
                landing_oid: None,
                unpushed_oid: Some(fixture.app_base.clone()),
                push_failed_unix_ms: None,
            })
            .collect();
        fixture.shared.persist_locked(&state).unwrap();
    }
    let mut calls = VecDeque::from([
        (
            fixture.clone.clone(),
            "push",
            Err(anyhow!("push timed out")),
        ),
        (
            fixture.clone.clone(),
            "fetch",
            Err(anyhow!("fetch timed out")),
        ),
        (second_clone, "push", Ok(succeeded_git_output())),
    ]);
    let mut times = VecDeque::from([1_000, 1_250]);
    push_landed_repositories_with(
        &fixture.shared,
        |_, clone, arguments| {
            let (expected_clone, operation, result) = calls.pop_front().unwrap();
            assert_eq!(clone, expected_clone);
            assert_eq!(arguments[0], operation);
            result
        },
        || times.pop_front().unwrap(),
    )
    .unwrap();
    assert!(calls.is_empty());
    assert!(times.is_empty());
    let persisted = load_or_initialize_state(&fixture.shared.paths).unwrap();
    let first = &persisted.integration.repositories[0];
    assert_eq!(
        first.unpushed_oid.as_deref(),
        Some(fixture.app_base.as_str())
    );
    assert_eq!(first.push_failed_unix_ms, Some(1_250));
    let second = &persisted.integration.repositories[1];
    assert_eq!(second.unpushed_oid, None);
    assert_eq!(second.push_failed_unix_ms, None);
    let report = fixture.push_report().unwrap();
    assert!(report.failed);
    assert!(report.detail.unwrap().contains("push timed out"));
    assert!(has_diagnostic_matching(
        &fixture.state(),
        &["fetch timed out"]
    ));
    push_landed_repositories_with(
        &fixture.shared,
        |_, _, _| panic!("the timed-out repository is still cooling down"),
        || 1_251,
    )
    .unwrap();
}

#[test]
fn a_refused_push_is_reported_and_retried_after_the_remote_work_is_merged() {
    let fixture = Fixture::new("refused-push");
    let (_proposal_id, app_commit) = fixture.propose_app_commit(
        "c1",
        "sketchpad/src/main.rs",
        "fn main() { /* c1 */ }\n",
        "c1",
    );
    fixture.integrate_next();
    fixture.validate();
    assert!(matches!(fixture.land(), LandingProgress::Progressed));
    assert_eq!(fixture.clone_head(), app_commit);

    let elsewhere = commit(&fixture.elsewhere, "notes/README.md", "# notes\n", "notes");
    git(&fixture.elsewhere, &["push", "--quiet", "origin", "main"]);
    fixture.maintain();
    let report = fixture.push_report().unwrap();
    assert!(report.failed, "{report:?}");
    assert!(report.detail.is_some());
    assert_eq!(fixture.remote_head(), elsewhere, "nothing else changed");
    let integration = fixture.integration().unwrap();
    assert_eq!(
        integration.unpushed_oid.as_deref(),
        Some(app_commit.as_str())
    );
    assert!(integration.push_failed_unix_ms.is_some());
    assert!(
        fixture.landing_held(),
        "unpushed landed work keeps its clone"
    );
    assert_eq!(
        ref_oid(&fixture.clone, "refs/remotes/origin/main"),
        elsewhere,
        "the refused push fetched what the remote gained"
    );
    // A retry waits its interval rather than hammering the remote.
    fixture.maintain();
    assert!(fixture.push_report().unwrap().failed);

    assert!(matches!(
        fixture.sync(),
        CanonicalSynchronizationProgress::Progressed
    ));
    let merged = fixture.integration().unwrap().oid.unwrap();
    assert!(is_ancestor(&fixture.clone, &elsewhere, &merged).unwrap());
    assert!(is_ancestor(&fixture.clone, &app_commit, &merged).unwrap());
    assert!(
        matches!(fixture.land(), LandingProgress::NotNeeded),
        "ungated"
    );
    fixture.validate();
    assert!(matches!(fixture.land(), LandingProgress::Progressed));
    assert_eq!(fixture.clone_head(), merged);
    fixture.maintain();
    assert_eq!(fixture.remote_head(), merged);
    assert!(!fixture.push_report().unwrap().failed);
    fixture.assert_integration_retired();
}

#[test]
fn a_remote_commit_is_merged_through_a_gated_integration() {
    let fixture = Fixture::new("remote-commit");
    let upstream = fixture.remote_gains("drawing/seeddesk-app.toml", "id = \"drawing\"\n");
    assert_eq!(
        fixture.clone_head(),
        fixture.app_base,
        "a fetch never moves the branch"
    );

    assert!(matches!(
        fixture.sync(),
        CanonicalSynchronizationProgress::Progressed
    ));
    let integration = fixture.integration().unwrap();
    assert_eq!(
        integration.base_oid.as_deref(),
        Some(fixture.app_base.as_str())
    );
    assert_eq!(integration.oid.as_deref(), Some(upstream.as_str()));
    assert!(fixture.landing_held());
    assert!(matches!(
        fixture.sync(),
        CanonicalSynchronizationProgress::NotNeeded
    ));

    assert!(matches!(fixture.land(), LandingProgress::NotNeeded));
    assert_eq!(fixture.clone_head(), fixture.app_base);
    fixture.validate();
    assert!(matches!(fixture.land(), LandingProgress::Progressed));
    assert_eq!(fixture.clone_head(), upstream);
    fixture.maintain();
    assert_eq!(fixture.integration(), None);
}

#[test]
fn a_clone_that_loses_the_recorded_base_blocks_without_landing() {
    for unborn in [false, true] {
        let fixture = Fixture::new("manually-rewound-clone");
        let upstream = fixture.remote_gains("notes/README.md", "# incoming\n");
        fixture.sync();
        fixture.validate();
        let before = fixture.integration().unwrap();
        let ancestor = ref_oid(&fixture.clone, "HEAD^");
        if unborn {
            git(&fixture.clone, &["update-ref", "-d", "refs/heads/main"]);
        } else {
            git(&fixture.clone, &["reset", "--hard", &ancestor]);
            assert!(contains(&fixture.clone, before.oid.as_deref(), Some(&ancestor)).unwrap());
        }

        assert!(matches!(
            fixture.sync(),
            CanonicalSynchronizationProgress::Halted
        ));
        let state = fixture.state();
        let ManagerPhase::Blocked { reason, recovery } = &state.persistent.phase else {
            panic!("a manual rewind did not block the manager");
        };
        if unborn {
            assert!(reason.contains("branch main has no commit"), "{reason}");
        } else {
            assert!(
                reason.contains(&format!("no longer contains {}", fixture.app_base)),
                "{reason}"
            );
        }
        assert!(recovery.contains("restore the branch"));
        assert!(recovery.contains("withdraw the proposals"));
        drop(state);
        assert_eq!(fixture.integration(), Some(before.clone()));
        // Even a previously validated integration leaves the person's
        // branch alone; the landing path defers to synchronization.
        fixture.land();
        assert_eq!(
            optional_commit(&fixture.clone, "HEAD").unwrap(),
            (!unborn).then_some(ancestor)
        );
        assert_eq!(fixture.remote_head(), upstream);
        assert_eq!(fixture.integration(), Some(before));
    }
}

#[test]
fn a_clone_that_moves_forward_still_updates_the_base_and_gates_its_landing() {
    for already_contained in [false, true] {
        let fixture = Fixture::new("forward-clone");
        let upstream = fixture.remote_gains("notes/README.md", "# incoming\n");
        fixture.sync();
        fixture.validate();
        let forward = if already_contained {
            git(&fixture.clone, &["reset", "--hard", &upstream]);
            upstream.clone()
        } else {
            commit(
                &fixture.clone,
                "notes/local.md",
                "# local\n",
                "person's forward commit",
            )
        };
        assert!(is_ancestor(&fixture.clone, &fixture.app_base, &forward).unwrap());
        assert!(matches!(
            fixture.sync(),
            CanonicalSynchronizationProgress::Progressed
        ));
        let integration = fixture.integration().unwrap();
        assert_eq!(integration.base_oid.as_deref(), Some(forward.as_str()));
        assert_eq!(integration.validated_oid, None);
        let merged = integration.oid.unwrap();
        assert!(is_ancestor(&fixture.clone, &upstream, &merged).unwrap());
        assert!(is_ancestor(&fixture.clone, &forward, &merged).unwrap());
        assert!(matches!(fixture.land(), LandingProgress::NotNeeded));
        assert_eq!(fixture.clone_head(), forward);
        fixture.validate();
        let landed = fixture.land();
        if already_contained {
            assert!(matches!(landed, LandingProgress::NotNeeded));
        } else {
            assert!(matches!(landed, LandingProgress::Progressed));
        }
        assert_eq!(fixture.clone_head(), merged);
    }
}

#[test]
fn an_untrusted_repository_mapping_reduction_waits_for_its_exact_decision() {
    let fixture = Fixture::new("repository-test-selection");
    let seeddesk = fixture.seeddesk_worktree("selection");
    let worktree = fixture.repository_worktree("selection", &fixture.app_base);
    commit(
        &worktree,
        "sketchpad/tjm.json",
        r#"{"seeddesk-app.toml":{"jobs":["job-a","job-b"]}}"#,
        "map the app",
    );
    commit(
        &worktree,
        "sketchpad/src/main.rs",
        "fn main() { /* ours */ }\n",
        "ours",
    );
    fixture.propose("selection", &seeddesk, &worktree, Some(&fixture.app_base));
    fixture.integrate_next();
    let before = fixture.integration().unwrap().oid.unwrap();
    let upstream = fixture.remote_gains("sketchpad/src/main.rs", "fn main() { /* theirs */ }\n");
    fixture.sync();
    let operation_id = {
        let mut state = fixture.state();
        let repair = state.persistent.repairs.last_mut().unwrap();
        repair.model = RepairModel::CodexLuna;
        repair.backend = RecordedRepairBackend::Codex;
        let operation_id = repair.operation_id.clone();
        let repair = repair.clone();
        state.persistent.phase = repair_chat_phase(&repair, &state.persistent);
        operation_id
    };
    let (chat_id, repair_worktree) =
        fixture.register_repository_repair(&operation_id, "selection-repair", &before);
    resolve_conflicting_merge(
        &repair_worktree,
        &upstream,
        &[("sketchpad/src/main.rs", "fn main() { /* both */ }\n")],
    );
    let narrowed = commit(
        &repair_worktree,
        "sketchpad/tjm.json",
        r#"{"seeddesk-app.toml":{"jobs":["job-a"]}}"#,
        "narrow tests in the repair",
    );
    fixture.accept_repository_repair(&operation_id, &chat_id, &narrowed);
    let decision =
        fixture.expect_unexpected_repair_decision("the repository mapping reduction did not hold");
    assert_eq!(
        decision.acceptance_paths,
        &[format!("app-repositories/{NAME}/sketchpad/tjm.json")]
    );
    assert!(decision.broker_paths.is_empty());
    assert_eq!(
        fixture.state().persistent.repairs.last().unwrap().status,
        RepairStatus::AwaitingDecision
    );
    assert_eq!(
        fixture.integration().unwrap().oid.as_deref(),
        Some(before.as_str())
    );
    accept_unexpected_repair(&fixture.shared, &operation_id, &decision.diff_sha256).unwrap();
    assert_eq!(
        fixture.integration().unwrap().oid.as_deref(),
        Some(narrowed.as_str())
    );
    assert_eq!(fixture.state().persistent.stable_repair_authorization, None);
}

/// First work in an empty repository (as when moving an app out) names no base: it lands by moving
/// the clone's unborn branch under the maintenance lock,
/// and its push creates the remote's branch; subsequent remote commits integrate normally.
#[test]
fn the_first_commit_lands_in_an_empty_repository_and_creates_its_remote_branch() {
    let fixture = Fixture::empty("empty-repository");
    assert_eq!(optional_commit(&fixture.clone, "HEAD").unwrap(), None);
    let seeddesk = fixture.seeddesk_worktree("n1");
    let worktree = fixture.orphan_worktree("n1");
    commit(
        &worktree,
        "sketchpad/seeddesk-app.toml",
        "id = \"sketchpad\"\n",
        "Move sketchpad in",
    );
    let first = commit(
        &worktree,
        "sketchpad/src/main.rs",
        "fn main() {}\n",
        "Move sketchpad's source in",
    );
    let proposal_id = fixture.propose("n1", &seeddesk, &worktree, None);
    let proposed = fixture.proposal_repositories(&proposal_id);
    assert_eq!(proposed.len(), 1);
    assert_eq!(proposed[0].base_oid, None, "the repository had no commit");
    assert_eq!(proposed[0].commit_oid, first);

    assert!(matches!(
        fixture.integrate_next(),
        ProposalIntegrationProgress::Progressed
    ));
    let integration = fixture.integration().unwrap();
    assert_eq!(integration.branch, "main");
    assert_eq!(integration.base_oid, None);
    assert_eq!(
        integration.oid.as_deref(),
        Some(first.as_str()),
        "the first commit is taken whole"
    );
    assert_eq!(
        ref_oid(&fixture.clone, &integration.reference),
        first,
        "the integration commit is published in the clone"
    );
    assert!(fixture.landing_held(), "integrating work holds the clone");

    assert!(matches!(fixture.land(), LandingProgress::NotNeeded));
    fixture.validate();
    let held = fixture.acquire_clone_lock();
    assert!(matches!(fixture.land(), LandingProgress::Halted));
    assert_eq!(optional_commit(&fixture.clone, "HEAD").unwrap(), None);
    drop(held);

    assert!(matches!(fixture.land(), LandingProgress::Progressed));
    assert_eq!(current_branch(&fixture.clone), "main");
    assert_eq!(fixture.clone_head(), first);
    assert!(fixture.clone.join("sketchpad/src/main.rs").is_file());
    assert_eq!(git(&fixture.clone, &["status", "--porcelain"]), "");
    assert_eq!(fixture.canonical_head(), fixture.base_oid);
    assert_eq!(
        fixture.proposal_status(&proposal_id),
        ProposalStatus::Landed {
            canonical_oid: fixture.base_oid.clone()
        }
    );
    let integration = fixture.integration().unwrap();
    assert_eq!(integration.base_oid.as_deref(), Some(first.as_str()));
    assert_eq!(integration.landing_oid, None);
    assert_eq!(integration.unpushed_oid.as_deref(), Some(first.as_str()));
    assert!(
        fixture.landing_held(),
        "unpushed landed work keeps its clone"
    );
    assert_eq!(
        optional_commit(&fixture.remote, "refs/heads/main").unwrap(),
        None,
        "the remote has no branch before the push"
    );

    fixture.maintain();
    assert_eq!(fixture.remote_head(), first);
    assert!(fixture.push_report().is_some_and(|report| !report.failed));
    fixture.assert_integration_retired();
    git(&fixture.clone, &["fetch", "--quiet", "--prune", "origin"]);
    assert_eq!(ref_oid(&fixture.clone, "refs/remotes/origin/main"), first);
    assert!(matches!(
        fixture.sync(),
        CanonicalSynchronizationProgress::NotNeeded
    ));

    git(
        &fixture.elsewhere,
        &["pull", "--quiet", "--ff-only", "origin", "main"],
    );
    let upstream = fixture.remote_gains("drawing/seeddesk-app.toml", "id = \"drawing\"\n");
    assert_eq!(
        fixture.clone_head(),
        first,
        "a fetch never moves the branch"
    );
    assert!(matches!(
        fixture.sync(),
        CanonicalSynchronizationProgress::Progressed
    ));
    let integration = fixture.integration().unwrap();
    assert_eq!(integration.base_oid.as_deref(), Some(first.as_str()));
    assert_eq!(integration.oid.as_deref(), Some(upstream.as_str()));
    assert!(fixture.landing_held());
    assert!(matches!(fixture.land(), LandingProgress::NotNeeded));
    assert_eq!(fixture.clone_head(), first);
    fixture.validate();
    assert!(matches!(fixture.land(), LandingProgress::Progressed));
    assert_eq!(fixture.clone_head(), upstream);
    fixture.maintain();
    fixture.assert_integration_retired();
}

#[test]
fn a_conflict_with_remote_work_becomes_a_repair_chat_in_that_repository() {
    let fixture = Fixture::new("remote-conflict");
    let (before, upstream) = fixture.stage_remote_conflict(
        "d1",
        "fn main() { /* ours */ }\n",
        "fn main() { /* theirs */ }\n",
    );

    assert!(matches!(
        fixture.sync(),
        CanonicalSynchronizationProgress::Progressed
    ));
    let (operation_id, repositories) = {
        let state = fixture.state();
        let ManagerPhase::RepairingInChat {
            operation_id,
            operation,
            base_oid,
            incoming_oid,
            repositories,
            ..
        } = &state.persistent.phase
        else {
            panic!("expected a repair chat, found {:?}", state.persistent.phase);
        };
        assert_eq!(*operation, GitOperationKind::MergeRepository);
        assert_eq!(base_oid, &fixture.base_oid, "SeedDesk takes no part");
        assert_eq!(*incoming_oid, None);
        (operation_id.clone(), repositories.clone())
    };
    assert_eq!(
        repositories,
        vec![RepairRepository {
            name: NAME.to_owned(),
            before_oid: Some(before.clone()),
            target_oid: Some(upstream.clone()),
            resulting_oid: None,
        }]
    );
    assert_eq!(
        fixture.integration().unwrap().oid.as_deref(),
        Some(before.as_str()),
        "nothing is taken in before the chat resolves it"
    );

    let (chat_id, repair_worktree) =
        fixture.register_repository_repair(&operation_id, "r1", &before);
    let resolved = resolve_conflicting_merge(
        &repair_worktree,
        &upstream,
        &[(
            "sketchpad/src/main.rs",
            "fn main() { /* ours and theirs */ }\n",
        )],
    );
    fixture.accept_repository_repair(&operation_id, &chat_id, &resolved);
    let integration = fixture.integration().unwrap();
    assert_eq!(integration.oid.as_deref(), Some(resolved.as_str()));
    assert_eq!(
        integration.validated_oid, None,
        "the resolution is gated again"
    );
    assert_eq!(
        head_oid(&repository_worktree_path(&fixture.shared, NAME)),
        resolved
    );
    assert!(matches!(
        fixture.sync(),
        CanonicalSynchronizationProgress::NotNeeded
    ));
    fixture.validate();
    assert!(matches!(fixture.land(), LandingProgress::Progressed));
    fixture.maintain();
    assert_eq!(fixture.remote_head(), resolved);
    fixture.assert_integration_retired();
    assert_eq!(
        find_repair(&fixture.state().persistent.repairs, &operation_id)
            .unwrap()
            .status,
        RepairStatus::Approved
    );
}

#[track_caller]
fn repository_person_only_repair(path: &str, content: &str) {
    let fixture = Fixture::new("repair-license-exception");
    let (before, upstream) = fixture.stage_remote_conflict(
        "e1",
        "fn main() { /* e1 */ }\n",
        "fn main() { /* other */ }\n",
    );
    fixture.sync();
    let operation_id = match &fixture.state().persistent.phase {
        ManagerPhase::RepairingInChat { operation_id, .. } => operation_id.clone(),
        phase => panic!("expected a repair chat, found {phase:?}"),
    };
    let (chat_id, repair_worktree) =
        fixture.register_repository_repair(&operation_id, "r2", &before);
    let resolved = resolve_conflicting_merge(
        &repair_worktree,
        &upstream,
        &[("sketchpad/src/main.rs", "fn main() {}\n"), (path, content)],
    );
    fixture.accept_repository_repair(&operation_id, &chat_id, &resolved);
    let decision = fixture.expect_unexpected_repair_decision("expected a decision");
    assert_eq!(
        decision.acceptance_paths,
        [format!("app-repositories/{NAME}/{path}")]
    );
    let patch = fs::read_to_string(decision.patch_path).unwrap();
    assert!(patch.contains(&format!("b/app-repositories/{NAME}/{path}")));
    assert_eq!(
        fixture.integration().unwrap().oid.as_deref(),
        Some(before.as_str()),
        "nothing is taken before the person decides"
    );

    accept_unexpected_repair(&fixture.shared, &operation_id, &decision.diff_sha256).unwrap();
    assert_eq!(
        fixture.integration().unwrap().oid.as_deref(),
        Some(resolved.as_str())
    );
}

#[test]
fn a_repair_touching_a_repository_license_exception_waits_for_a_person() {
    repository_person_only_repair("sketchpad/third-party-license-exceptions.json", "{}\n");
}
#[test]
fn a_repository_dependency_audit_requires_exact_person_approval() {
    for criterion in ["safe-to-run", "safe-to-deploy"] {
        repository_person_only_repair(
            "supply-chain/audits.toml",
            &format!("[[audits.fixture]]\nversion = '1.0.0'\ncriteria = '{criterion}'\n"),
        );
    }
}

#[test]
fn a_proposal_conflict_in_a_repository_is_handed_back_with_its_integration_commit() {
    let fixture = Fixture::new("proposal-conflict");
    fixture.propose_app_commit(
        "f1",
        "sketchpad/src/main.rs",
        "fn main() { /* f1 */ }\n",
        "f1",
    );
    fixture.integrate_next();
    let integrated = fixture.integration().unwrap().oid.unwrap();

    let second_seeddesk = fixture.seeddesk_worktree("f2");
    let second = fixture.repository_worktree("f2", &fixture.app_base);
    let second_commit = commit(
        &second,
        "sketchpad/src/main.rs",
        "fn main() { /* f2 */ }\n",
        "f2",
    );
    let second_id = fixture.propose("f2", &second_seeddesk, &second, Some(&fixture.app_base));
    assert!(matches!(
        fixture.integrate_next(),
        ProposalIntegrationProgress::Progressed
    ));
    let ProposalStatus::Conflict {
        operation_id,
        integration_oid,
        repositories,
        ..
    } = fixture.proposal_status(&second_id)
    else {
        panic!(
            "expected a conflict, found {:?}",
            fixture.proposal_status(&second_id)
        );
    };
    assert_eq!(integration_oid, fixture.base_oid);
    assert_eq!(
        repositories,
        vec![RepositoryCommit {
            name: NAME.to_owned(),
            oid: integrated.clone(),
        }]
    );
    assert_eq!(
        fixture.integration().unwrap().oid.as_deref(),
        Some(integrated.as_str()),
        "the conflicting proposal left the integration as it was"
    );
    assert!(!reconcile_chat_owned_conflicts(&fixture.shared).unwrap());

    let resolved = resolve_conflicting_merge(
        &second,
        &integrated,
        &[("sketchpad/src/main.rs", "fn main() { /* both */ }\n")],
    );
    assert!(!reconcile_chat_owned_conflicts(&fixture.shared).unwrap());
    // The proposal changes the asset repository alone, so its chat hands back
    // that repository's commit and no SeedDesk commit of its own.
    hand_back_conflict_resolution(
        &fixture.shared,
        &second_id,
        &operation_id,
        "mutator/f2/chat-1",
        None,
        &[RepositoryCommit {
            name: NAME.to_owned(),
            oid: resolved.clone(),
        }],
    )
    .unwrap();
    assert_eq!(fixture.proposal_status(&second_id), ProposalStatus::Queued);
    let recorded = fixture.proposal_repositories(&second_id);
    assert_eq!(recorded[0].commit_oid, resolved);
    assert_eq!(recorded[0].base_oid.as_deref(), Some(integrated.as_str()));
    assert_ne!(recorded[0].commit_oid, second_commit);
    fixture.integrate_next();
    assert_eq!(
        fixture.integration().unwrap().oid.as_deref(),
        Some(resolved.as_str())
    );
}

#[test]
fn a_documentation_proposal_putting_back_an_older_repository_file_is_blocked() {
    let fixture = Fixture::new("doc-repo-putback");
    fixture.propose_app_commit(
        "r1",
        "sketchpad/src/main.rs",
        "fn main() { /* r1 */ }\n",
        "r1",
    );
    fixture.integrate_next();
    let r1_oid = fixture.integration().unwrap().oid.unwrap();

    let r2_seeddesk = fixture.seeddesk_worktree("r2");
    let r2_worktree = fixture.repository_worktree("r2", &r1_oid);
    commit(
        &r2_worktree,
        "sketchpad/src/main.rs",
        "fn main() { /* r2 */ }\n",
        "r2",
    );
    fixture.propose("r2", &r2_seeddesk, &r2_worktree, Some(&fixture.app_base));
    fixture.integrate_next();
    let r2_oid = fixture.integration().unwrap().oid.unwrap();
    let sd_before = fixture
        .shared
        .lock_state()
        .unwrap()
        .persistent
        .integration
        .oid
        .clone()
        .unwrap();

    // A documentation proposal with a Markdown edit in SeedDesk and an asset
    // repository commit that merged R2 then R1 while keeping R1's code file.
    let doc_seeddesk = fixture.seeddesk_worktree("doc");
    let sd_doc = commit(&doc_seeddesk, "docs/app-note.md", "doc note\n", "sd doc");
    let doc_app = fixture.repository_worktree("doc", &r1_oid);
    let doc_contents = commit(&doc_app, "sketchpad/README.md", "# Doc\n", "app doc");
    let doc_tree = git(
        &fixture.clone,
        &["rev-parse", &format!("{doc_contents}^{{tree}}")],
    );
    let r2_tree = git(
        &fixture.clone,
        &["rev-parse", &format!("{r2_oid}^{{tree}}")],
    );
    let merged_r2 = git(
        &fixture.clone,
        &[
            "commit-tree",
            &r2_tree,
            "-p",
            &fixture.app_base,
            "-p",
            &r2_oid,
            "-m",
            "merge R2",
        ],
    );
    let doc_app_oid = git(
        &fixture.clone,
        &[
            "commit-tree",
            &doc_tree,
            "-p",
            &merged_r2,
            "-p",
            &r1_oid,
            "-m",
            "merge R1 keeping R1 file",
        ],
    );
    git(&doc_app, &["reset", "--quiet", "--hard", &doc_app_oid]);

    let (doc_id, _, _) = submit_proposal(
        &fixture.shared,
        ProposalSubmission {
            hot_reloadable: false,
            documentation_only: true,
            repositories: &[ProposalRepository {
                name: NAME.to_owned(),
                worktree: doc_app,
                base_oid: Some(fixture.app_base.clone()),
                commit_oid: doc_app_oid,
            }],
            ..test_submission(
                "mutator/doc/chat-1",
                "doc putback",
                &doc_seeddesk,
                &fixture.base_oid,
                &sd_doc,
            )
        },
    )
    .unwrap();
    let doc_id = doc_id.unwrap();
    approve_documentation_proposal(&fixture.shared, &doc_id, &sd_doc).unwrap();

    assert!(matches!(
        fixture.integrate_next(),
        ProposalIntegrationProgress::Progressed
    ));
    let ProposalStatus::Blocked { reason } = fixture.proposal_status(&doc_id) else {
        panic!(
            "expected blocked, got {:?}",
            fixture.proposal_status(&doc_id)
        );
    };
    assert!(reason.contains("sketchpad/src/main.rs"), "{reason}");
    assert!(reason.contains("documentation change"), "{reason}");
    assert_eq!(
        fixture
            .shared
            .lock_state()
            .unwrap()
            .persistent
            .integration
            .oid
            .as_deref(),
        Some(sd_before.as_str()),
        "SeedDesk's integration must not move"
    );
    assert_eq!(
        fixture.integration().unwrap().oid.as_deref(),
        Some(r2_oid.as_str()),
        "asset repository's integration must not move"
    );
}

#[test]
fn every_repository_range_is_classified_by_the_manager_itself() {
    let fixture = Fixture::new("classification");
    let seeddesk = fixture.seeddesk_worktree("g1");
    let worktree = fixture.repository_worktree("g1", &fixture.app_base);
    let documentation = commit(&worktree, "sketchpad/README.md", "# Sketchpad\n", "docs");
    let submit_as = |chat_id: &str,
                     hot_reloadable: bool,
                     documentation_only: bool,
                     repositories: &[ProposalRepository]| {
        submit_proposal(
            &fixture.shared,
            ProposalSubmission {
                hot_reloadable,
                documentation_only,
                repositories,
                ..test_submission(
                    chat_id,
                    "classification",
                    &seeddesk,
                    &fixture.base_oid,
                    &fixture.base_oid,
                )
            },
        )
    };
    let submit =
        |hot_reloadable: bool, documentation_only: bool, repositories: &[ProposalRepository]| {
            submit_as(
                "mutator/g1/chat-1",
                hot_reloadable,
                documentation_only,
                repositories,
            )
        };
    let part = |commit_oid: &str| ProposalRepository {
        name: NAME.to_owned(),
        worktree: worktree.clone(),
        base_oid: Some(fixture.app_base.clone()),
        commit_oid: commit_oid.to_owned(),
    };
    let error = submit(true, false, &[part(&documentation)]).unwrap_err();
    assert!(format!("{error:#}").contains("Markdown-only"), "{error:#}");
    let (proposal_id, _, _) = submit(false, true, &[part(&documentation)]).unwrap();
    approve_documentation_proposal(&fixture.shared, &proposal_id.unwrap(), &fixture.base_oid)
        .unwrap();

    let code = commit(
        &worktree,
        "sketchpad/src/main.rs",
        "fn main() { /* g1 */ }\n",
        "code",
    );
    let error = submit(false, true, &[part(&code)]).unwrap_err();
    assert!(
        format!("{error:#}").contains("generation-only"),
        "{error:#}"
    );
    submit(true, false, &[part(&code)]).unwrap();

    let error = submit_as("mutator/g2/chat-1", true, false, &[part(&documentation)]).unwrap_err();
    assert!(
        format!("{error:#}").contains("not submitted commit"),
        "a worktree that moved on is refused: {error:#}"
    );
    let error = submit_as(
        "mutator/g2/chat-1",
        true,
        false,
        &[ProposalRepository {
            worktree: seeddesk.clone(),
            ..part(&code)
        }],
    )
    .unwrap_err();
    assert!(
        format!("{error:#}").contains("is not a worktree of"),
        "a worktree of another repository is refused: {error:#}"
    );
}

/// A repair chat keeps follow-up validation repairs even if integration adds a new repository:
/// registering its worktree at the repair's start checks only that worktree (never prior bound
/// state),
/// and a worktree in an unconfigured repository is refused with an actionable message.
#[test]
fn a_repair_chat_keeps_the_next_repair_and_registers_the_worktrees_it_opens_later() {
    let fixture = Fixture::new("inherited-chat");
    let chat_id = "mutator/h1/chat-1";
    let chat_seeddesk = fixture.seeddesk_worktree("h1");
    let model = RepairModel::ClaudeOpus56;
    fixture.state().persistent.repairs.push(RepairRecord {
        resulting_oid: Some(fixture.base_oid.clone()),
        status: RepairStatus::Approved,
        repair_chat: Some(RepairChatBinding {
            chat_id: chat_id.to_owned(),
            worktree: chat_seeddesk.clone(),
            base_oid: fixture.base_oid.clone(),
            repositories: Vec::new(),
        }),
        ..test_repair_record("predecessor", &fixture.base_oid, model)
    });
    let upstream = fixture.remote_gains("drawing/seeddesk-app.toml", "id = \"drawing\"\n");
    fixture.sync();
    enable_every_repair_provider(&fixture.shared);
    register_validation_failure(&fixture.shared, &fixture.base_oid).unwrap();
    let successor = fixture
        .state()
        .persistent
        .repairs
        .iter()
        .find(|repair| repair.status == RepairStatus::AwaitingEdits)
        .cloned()
        .unwrap();
    assert_eq!(
        successor.repositories,
        vec![RepairRepository {
            name: NAME.to_owned(),
            before_oid: Some(upstream.clone()),
            target_oid: None,
            resulting_oid: None,
        }]
    );
    assert_eq!(
        successor.repair_chat,
        Some(RepairChatBinding {
            chat_id: chat_id.to_owned(),
            worktree: chat_seeddesk.clone(),
            base_oid: fixture.base_oid.clone(),
            repositories: Vec::new(),
        }),
        "the chat that produced the commit keeps the repair that follows it"
    );
    let operation_id = successor.operation_id;
    assert!(matches!(
        &fixture.state().persistent.phase,
        ManagerPhase::RepairingInChat { operation_id: current, .. } if *current == operation_id
    ));
    let register = |worktrees: &[RepositoryWorktree]| {
        register_repair_chat_with_repositories(
            &fixture.shared,
            &operation_id,
            chat_id,
            &chat_seeddesk,
            &fixture.base_oid,
            worktrees,
        )
    };

    // The chat has moved on in SeedDesk since it was bound, and nothing of
    // that is asked about again.
    commit(&chat_seeddesk, "notes/repair.md", "found it\n", "moved on");
    seeddesk_atomic_file::write(chat_seeddesk.join("draft.txt"), "uncommitted\n").unwrap();

    // A worktree opened anywhere but on the repair's start there is refused.
    let stale = fixture.repository_worktree("h0", &fixture.app_base);
    let error = register(&[RepositoryWorktree {
        name: NAME.to_owned(),
        worktree: stale,
    }])
    .unwrap_err();
    assert!(
        format!("{error:#}").contains("does not build on the repair's start there"),
        "{error:#}"
    );

    // The worktree opened at the repair's start is taken, even once the
    // chat's agent has begun working in it.
    let worktree = fixture.repository_worktree("h1", &upstream);
    seeddesk_atomic_file::write(worktree.join("drawing/draft.txt"), "begun\n").unwrap();
    let added = [RepositoryWorktree {
        name: NAME.to_owned(),
        worktree: worktree.clone(),
    }];
    register(&added).unwrap();
    let bound = |fixture: &Fixture| match &fixture.state().persistent.phase {
        ManagerPhase::RepairingInChat {
            repair_chat: Some(binding),
            ..
        } => binding.clone(),
        phase => panic!("expected the repair with its chat, found {phase:?}"),
    };
    assert_eq!(bound(&fixture).repositories, added);
    assert_eq!(bound(&fixture).chat_id, chat_id);

    // Registered, it is not checked again either.
    commit(
        &worktree,
        "drawing/src/main.rs",
        "fn main() {}\n",
        "repair in the repository",
    );
    seeddesk_atomic_file::write(worktree.join("drawing/later.txt"), "later\n").unwrap();
    register(&added).unwrap();
    assert_eq!(bound(&fixture).repositories, added);

    let elsewhere = fixture.chats.path().join("h1-more-apps");
    fs::create_dir_all(&elsewhere).unwrap();
    let error = register(&[
        added[0].clone(),
        RepositoryWorktree {
            name: "more-apps".to_owned(),
            worktree: elsewhere,
        },
    ])
    .unwrap_err();
    assert_eq!(
        format!("{error:#}"),
        "more-apps is not one of the asset repositories set up on this computer, so the Merge \
         Manager cannot take work there into its repair"
    );
    assert_eq!(bound(&fixture).repositories, added);

    let other = fixture.seeddesk_worktree("h2");
    let error = register_repair_chat_with_repositories(
        &fixture.shared,
        &operation_id,
        "mutator/h2/chat-1",
        &other,
        &fixture.base_oid,
        &[RepositoryWorktree {
            name: NAME.to_owned(),
            worktree: fixture.repository_worktree("h2", &upstream),
        }],
    )
    .unwrap_err();
    assert!(
        format!("{error:#}").contains("a different Mutator chat"),
        "{error:#}"
    );
    assert_eq!(bound(&fixture).chat_id, chat_id);
}

#[track_caller]
fn landed_with_failed_push(label: &str) -> (Fixture, String) {
    let fixture = Fixture::new(label);
    let (_proposal_id, landed) =
        fixture.propose_app_commit("push-debt", "notes.txt", "landed\n", "landing");
    fixture.integrate_next();
    fixture.validate();
    assert!(matches!(fixture.land(), LandingProgress::Progressed));
    push_landed_repositories_with(
        &fixture.shared,
        |_, clone, arguments| {
            if arguments[0] == "push" {
                Err(anyhow!("injected failed push"))
            } else {
                run_git_os(clone, arguments.iter().map(OsString::from))
            }
        },
        || 1,
    )
    .unwrap();
    assert_eq!(
        fixture.integration().unwrap().unpushed_oid.as_deref(),
        Some(landed.as_str())
    );
    (fixture, landed)
}

#[test]
fn rewound_and_missing_branches_keep_unpushed_landings_until_restored() {
    for missing in [false, true] {
        let (fixture, landed) = landed_with_failed_push("branch-refusal");
        let integration = fixture.integration().unwrap();
        if missing {
            git(&fixture.clone, &["update-ref", "-d", "refs/heads/main"]);
        } else {
            git(&fixture.clone, &["reset", "--hard", &fixture.app_base]);
        }
        let due = push_retry_due_ms();
        push_landed_repositories_with(
            &fixture.shared,
            |_, _, _| panic!("a missing landing must not be pushed or fetched"),
            || due,
        )
        .unwrap();
        retire_idle_repository_integrations(&fixture.shared).unwrap();
        assert_eq!(
            fixture.integration().unwrap().unpushed_oid.as_deref(),
            Some(landed.as_str())
        );
        assert!(integration.worktree.is_dir());
        assert!(optional_commit(&fixture.clone, &integration.reference)
            .unwrap()
            .is_some());
        assert!(fixture.landing_held());
        assert_eq!(fixture.remote_head(), fixture.app_base);
        let report = fixture.push_report().unwrap();
        assert!(report.failed);
        assert!(report.detail.unwrap().contains("no longer contains it"));

        git(&fixture.clone, &["update-ref", "refs/heads/main", &landed]);
        git(&fixture.clone, &["reset", "--hard", &landed]);
        let descendant = commit(&fixture.clone, "later.txt", "later\n", "later work");
        push_landed_repositories_with(
            &fixture.shared,
            |_, clone, arguments| run_git_os(clone, arguments.iter().map(OsString::from)),
            || due * 2,
        )
        .unwrap();
        assert_eq!(fixture.remote_head(), descendant);
        assert_eq!(fixture.integration().unwrap().unpushed_oid, None);
        retire_idle_repository_integrations(&fixture.shared).unwrap();
        fixture.assert_integration_retired();
    }
}

#[test]
fn push_sends_the_captured_tip_and_never_settles_a_newer_obligation() {
    let (fixture, landed) = landed_with_failed_push("captured-push");
    let captured = commit(&fixture.clone, "later.txt", "captured\n", "captured tip");
    let mut newer = None;
    let due = push_retry_due_ms();
    push_landed_repositories_with(
        &fixture.shared,
        |_, clone, arguments| {
            assert_eq!(arguments[0], "push");
            assert_eq!(arguments[4], format!("{captured}:refs/heads/main"));
            let next = commit(clone, "newer.txt", "newer\n", "newer landing");
            {
                let mut state = fixture.state();
                let integration = &mut state.persistent.integration.repositories[0];
                integration.unpushed_oid = Some(next.clone());
                integration.push_failed_unix_ms = Some(7);
            }
            newer = Some(next);
            run_git_os(clone, arguments.iter().map(OsString::from))
        },
        || due,
    )
    .unwrap();
    assert_eq!(fixture.remote_head(), captured);
    let integration = fixture.integration().unwrap();
    assert_eq!(integration.unpushed_oid, newer);
    assert_eq!(integration.push_failed_unix_ms, Some(7));
    assert!(
        fixture.push_report().unwrap().failed,
        "the older push cannot report the newer work as delivered"
    );
    assert_ne!(captured, landed);
}

#[test]
fn repair_history_keeps_repositories_only_for_open_exact_transactions() {
    let fixture = Fixture::new("repair-liveness");
    let mut state = fixture.state().persistent.clone();
    let repair = RepairRecord {
        resulting_oid: Some(fixture.base_oid.clone()),
        status: RepairStatus::Approved,
        repositories: vec![RepairRepository {
            name: NAME.to_owned(),
            before_oid: Some(fixture.app_base.clone()),
            target_oid: None,
            resulting_oid: Some(fixture.app_base.clone()),
        }],
        ..test_repair_record("liveness", &fixture.base_oid, RepairModel::CodexSol)
    };
    state.repairs = vec![repair.clone()];
    state.integration.validated_oid = state.integration.oid.clone();
    assert!(
        !repository_in_use(&state, NAME),
        "completed history is not work"
    );
    for status in [
        RepairStatus::AwaitingEdits,
        RepairStatus::AwaitingApproval,
        RepairStatus::AwaitingDecision,
    ] {
        state.repairs[0].status = status;
        assert!(repository_in_use(&state, NAME));
    }
    state.repairs[0] = repair.clone();
    let phases = [
        repair_chat_phase(&repair, &state),
        ManagerPhase::AwaitingRepairApproval {
            operation_id: repair.operation_id.clone(),
            repaired_oid: fixture.base_oid.clone(),
        },
        ManagerPhase::AwaitingUnexpectedRepairDecision {
            operation_id: repair.operation_id.clone(),
            before_oid: fixture.base_oid.clone(),
            repaired_oid: fixture.base_oid.clone(),
            diff_sha256: "digest".to_owned(),
            broker_paths: vec![],
            acceptance_paths: vec![],
            patch_path: PathBuf::from("patch"),
            validation_output_path: None,
        },
    ];
    for phase in phases {
        state.phase = phase;
        assert!(
            repository_in_use(&state, NAME),
            "current durable adoption stays live"
        );
        state.repairs[0].operation_id = "stale".to_owned();
        assert!(!repository_in_use(&state, NAME));
        state.repairs[0] = repair.clone();
    }
    state.phase = ManagerPhase::AwaitingRepairApproval {
        operation_id: repair.operation_id.clone(),
        repaired_oid: "different".to_owned(),
    };
    assert!(!repository_in_use(&state, NAME));
    state.phase = ManagerPhase::Idle;
    state.integration.validated_oid = None;
    assert!(
        repository_in_use(&state, NAME),
        "exact pending gate retains its input"
    );
    state.repairs[0].status = RepairStatus::Superseded;
    state.repairs[0].clean_validation_retry = true;
    assert!(
        repository_in_use(&state, NAME),
        "retry predecessor awaits its successor gate"
    );
    state.integration.validated_oid = state.integration.oid.clone();
    assert!(!repository_in_use(&state, NAME));

    let (landing_fixture, landed) = landed_with_failed_push("landing-intent-liveness");
    {
        let mut state = landing_fixture.state();
        state.persistent.phase = ManagerPhase::Idle;
        let integration = &mut state.persistent.integration.repositories[0];
        integration.unpushed_oid = None;
        integration.push_failed_unix_ms = None;
        integration.landing_oid = Some(landed);
        assert!(!integration.has_work());
        assert!(!repository_in_use(&state.persistent, NAME));
        landing_fixture.shared.persist_locked(&state).unwrap();
    }
    let integration = landing_fixture.integration().unwrap();
    retire_idle_repository_integrations(&landing_fixture.shared).unwrap();
    assert_eq!(landing_fixture.integration().as_ref(), Some(&integration));
    assert!(landing_fixture.landing_held());
    assert!(integration.worktree.exists());
    assert_eq!(
        optional_commit(&landing_fixture.clone, &integration.reference).unwrap(),
        integration.oid
    );
    {
        let mut state = landing_fixture.state();
        state.persistent.integration.repositories[0].landing_oid = None;
        landing_fixture.shared.persist_locked(&state).unwrap();
    }
    retire_idle_repository_integrations(&landing_fixture.shared).unwrap();
    landing_fixture.assert_integration_retired();
    assert_eq!(
        optional_commit(&landing_fixture.clone, &integration.reference).unwrap(),
        None
    );
}

#[test]
fn an_audit_in_a_repository_without_a_before_commit_holds_the_exact_result() {
    let fixture = Fixture::empty("unborn-audit-repair");
    let seeddesk = fixture.seeddesk_worktree("first");
    let app = fixture.orphan_worktree("first");
    let first = commit(
        &app,
        "sketchpad/seeddesk-app.toml",
        "id = 'sketchpad'\n",
        "First app",
    );
    fixture.propose("first", &seeddesk, &app, None);
    fixture.integrate_next();
    let audit = commit(
        &app,
        "supply-chain/audits.toml",
        "[[audits.fixture]]\nversion = '1.0.0'\ncriteria = ['safe-to-run', 'safe-to-deploy']\n",
        "First audit",
    );
    let op = "unborn-audit";
    let chat = "mutator/first/chat-1";
    let output = fixture
        .shared
        .paths
        .validation_directory
        .join("audit-failure.log");
    seeddesk_atomic_file::write(&output, "fixture failed gate\n").unwrap();
    {
        let mut state = fixture.state();
        state.persistent.integration.validation =
            Some(test_failed_validation(&fixture.base_oid, 1, output));
        let repair = RepairRecord {
            instruction_id: Some("550e8400-e29b-41d4-a716-446655440000".to_owned()),
            repositories: vec![RepairRepository {
                name: NAME.to_owned(),
                before_oid: None,
                target_oid: None,
                resulting_oid: None,
            }],
            repair_chat: Some(RepairChatBinding {
                chat_id: chat.to_owned(),
                worktree: seeddesk,
                base_oid: fixture.base_oid.clone(),
                repositories: vec![RepositoryWorktree {
                    name: NAME.to_owned(),
                    worktree: app,
                }],
            }),
            ..test_repair_record(op, &fixture.base_oid, RepairModel::CodexAstra63)
        };
        state.persistent.phase = repair_chat_phase(&repair, &state.persistent);
        state.persistent.repairs.push(repair);
    }
    fixture.accept_repository_repair(op, chat, &audit);
    let decision =
        fixture.expect_unexpected_repair_decision("unborn repository audit was not held");
    assert_eq!(
        decision.acceptance_paths,
        &[format!("app-repositories/{NAME}/supply-chain/audits.toml")]
    );
    let patch = fs::read_to_string(decision.patch_path).unwrap();
    assert!(patch.contains("safe-to-deploy"));
    assert_eq!(
        fixture.integration().unwrap().oid.as_deref(),
        Some(first.as_str())
    );
    assert_eq!(fixture.scratch_head(), fixture.base_oid);
    accept_unexpected_repair(&fixture.shared, op, &decision.diff_sha256).unwrap();
    assert_eq!(
        fixture.integration().unwrap().oid.as_deref(),
        Some(audit.as_str())
    );
    assert_eq!(fixture.integration().unwrap().validated_oid, None);
}

#[test]
fn a_push_reaches_a_repository_with_its_kept_sign_in_only_through_gits_environment() {
    let (_home, locations) = temp_locations();
    let token = TOKEN;
    let entry = configuration::add_with_trust(
        &locations,
        &format!("https://me:{token}@example.invalid/{NAME}.git"),
        None,
        RepositoryTrust::CoDev,
    )
    .unwrap();
    let envs = |command: &Command| -> BTreeMap<String, String> {
        command_env_map(command)
            .into_iter()
            .filter_map(|(key, value)| Some((key, value?)))
            .collect()
    };
    let clone = init_clone_with_origin(&locations, entry.name.as_str(), &entry.url);
    let command = repository_network_git(&locations, &clone, None).unwrap();
    let environment = envs(&command);
    let helper = std::env::current_exe().unwrap();
    assert_eq!(environment["GIT_ALLOW_PROTOCOL"], "https:ssh:file");
    assert_eq!(environment["GIT_CONFIG_COUNT"], "3");
    assert_eq!(environment["GIT_CONFIG_KEY_0"], "http.followRedirects");
    assert_eq!(environment["GIT_CONFIG_VALUE_0"], "false");
    assert_eq!(
        environment["GIT_CONFIG_VALUE_1"], "",
        "the person's helpers are emptied first"
    );
    assert_eq!(
        environment["GIT_CONFIG_VALUE_2"],
        format!(
            "!'{}' {} {NAME}",
            helper.display(),
            seeddesk_asset_repositories::credentials::HELPER_ARGUMENT
        )
    );
    for word in command
        .get_args()
        .chain(command.get_envs().filter_map(|(_, value)| value))
    {
        assert!(!word.to_string_lossy().contains(token), "{word:?}");
    }

    let other = init_clone_with_origin(&locations, "other", "https://example.invalid/other.git");
    let command = repository_network_git(&locations, &other, None).unwrap();
    let environment = envs(&command);
    assert_eq!(
        environment["GIT_CONFIG_COUNT"], "1",
        "a repository without a kept sign-in keeps the person's own helpers"
    );
    assert_eq!(environment["GIT_CONFIG_KEY_0"], "http.followRedirects");
    assert_eq!(environment["GIT_CONFIG_VALUE_0"], "false");
    assert_eq!(
        environment["GIT_ALLOW_PROTOCOL"], "https:ssh:file",
        "every push and fetch is held to the transports SeedDesk allows"
    );
}

#[test]
fn a_push_is_refused_while_the_clones_address_is_one_seeddesk_does_not_reach() {
    let (_home, locations) = temp_locations();
    let token = TOKEN;
    let clone = init_clone_with_origin(
        &locations,
        NAME,
        &format!("https://example.invalid/{NAME}.git"),
    );
    assert!(repository_network_git(&locations, &clone, None).is_ok());
    for (key, address, said) in [
        (
            "remote.origin.url",
            format!("http://example.invalid/{NAME}.git"),
            "“http://” addresses are not encrypted",
        ),
        (
            "remote.origin.url",
            format!("ftp://me:{token}@example.invalid/{NAME}.git"),
            "“ftp://” addresses are not encrypted",
        ),
        (
            "remote.origin.pushurl",
            format!("ssh://me:{token}@example.invalid/{NAME}.git"),
            "holds a password",
        ),
    ] {
        git(&clone, &["config", key, &address]);
        let refused = refused_network_git(&locations, &clone);
        assert!(refused.contains(said), "{refused}");
        assert!(refused.contains("add it again"), "{refused}");
        assert!(!refused.contains(token), "{refused}");
        git(&clone, &["config", "--unset-all", key]);
        if key == "remote.origin.url" {
            git(
                &clone,
                &[
                    "config",
                    key,
                    &format!("https://example.invalid/{NAME}.git"),
                ],
            );
        }
    }
    assert!(repository_network_git(&locations, &clone, None).is_ok());
}

#[test]
fn a_push_is_refused_while_the_clones_address_still_holds_a_sign_in() {
    let (_home, locations) = temp_locations();
    let token = TOKEN;
    let clone = init_clone_with_origin(
        &locations,
        NAME,
        &format!("https://me:{token}@example.invalid/{NAME}.git"),
    );
    let refused = refused_network_git(&locations, &clone);
    assert!(refused.contains("copy holds a sign-in"), "{refused}");
    assert!(!refused.contains(token), "{refused}");
    git(
        &clone,
        &[
            "remote",
            "set-url",
            "origin",
            &format!("https://example.invalid/{NAME}.git"),
        ],
    );
    assert!(repository_network_git(&locations, &clone, None).is_ok());
    git(
        &clone,
        &[
            "config",
            "remote.origin.pushurl",
            &format!("https://@example.invalid/{NAME}.git"),
        ],
    );
    assert!(
        repository_network_git(&locations, &clone, None).is_err(),
        "a push address with empty userinfo is refused too"
    );
}

#[test]
fn git_output_is_redacted_whole_before_it_is_cut() {
    let token = TOKEN;
    // The address straddles the cut: cutting first would keep the token and
    // lose the `@` that marks it.
    let mut said = "x".repeat(MAX_DIAGNOSTIC_BYTES - 20);
    said.push_str(&format!(
        " 'https://me:{token}@example.invalid/{NAME}.git/'\n"
    ));
    let shown = redacted_output(said.as_bytes());
    assert!(!shown.contains(token), "{shown}");
    assert!(
        !shown.contains(TOKEN_PREFIX),
        "no part of it survives the cut: {shown}"
    );
    assert!(
        !bounded_output(said.as_bytes()).contains('@'),
        "the cut falls inside the address"
    );
}

#[test]
fn a_sign_in_past_the_diagnostic_bound_of_many_push_addresses_is_refused_too() {
    let (_home, locations) = temp_locations();
    let clone = init_clone_with_origin(
        &locations,
        NAME,
        &format!("https://example.invalid/{NAME}.git"),
    );
    let filler = "a".repeat(200);
    let mut written = 0;
    while written <= MAX_DIAGNOSTIC_BYTES {
        let address = format!("https://example.invalid/{filler}/{written}.git");
        git(
            &clone,
            &["config", "--add", "remote.origin.pushurl", &address],
        );
        written += address.len() + 1;
    }
    assert!(repository_network_git(&locations, &clone, None).is_ok());
    git(
        &clone,
        &[
            "config",
            "--add",
            "remote.origin.pushurl",
            &format!("https://me:{TOKEN}@example.invalid/last.git"),
        ],
    );
    let refused = refused_network_git(&locations, &clone);
    assert!(refused.contains("copy holds a sign-in"), "{refused}");
}

#[test]
fn external_repositories_are_ignored_by_synchronize_and_refused_for_proposals() {
    let fixture = Fixture::new("external-ignored");
    assert!(configuration::set_trust(
        &fixture.locations,
        &fixture.name(),
        RepositoryTrust::External,
        None,
    )
    .unwrap());

    let _upstream = fixture.remote_gains("drawing/seeddesk-app.toml", "id = \"drawing\"\n");
    assert!(matches!(
        fixture.sync(),
        CanonicalSynchronizationProgress::NotNeeded
    ));
    assert_eq!(fixture.integration(), None);
    assert!(!fixture.landing_held());
    assert_eq!(fixture.clone_head(), fixture.app_base);

    let worktree = fixture.repository_worktree("external-chat", &fixture.app_base);
    let commit_oid = commit(&worktree, "notes.txt", "change\n", "external change");
    let refused = check_proposal_repositories(
        &fixture.shared,
        &[ProposalRepository {
            name: NAME.to_owned(),
            worktree,
            base_oid: Some(fixture.app_base.clone()),
            commit_oid,
        }],
    )
    .err()
    .expect("proposals for external repositories must be refused");
    assert!(format!("{refused:#}").contains("external"), "{refused:#}");
}

/// The validation repair `fixture`'s gate failure starts, carried by the chat
/// `chat` from its SeedDesk worktree alone: the integration holds no work in
/// the asset repository, so the repair names none.
#[track_caller]
fn validation_repair_in_seeddesk_alone(fixture: &Fixture, chat: &str) -> (String, String, PathBuf) {
    fixture.state().persistent.proposals.push(test_proposal(
        "seeddesk-work",
        fixture.repository.path(),
        &fixture.base_oid,
        &fixture.base_oid,
        ProposalStatus::Integrated {
            integration_oid: fixture.base_oid.clone(),
        },
    ));
    enable_every_repair_provider(&fixture.shared);
    register_validation_failure(&fixture.shared, &fixture.base_oid).unwrap();
    let operation_id = match &fixture.state().persistent.phase {
        ManagerPhase::RepairingInChat {
            operation_id,
            repositories,
            ..
        } => {
            assert_eq!(
                repositories,
                &[],
                "the integration holds no repository work"
            );
            operation_id.clone()
        }
        phase => panic!("expected the repair with its chat, found {phase:?}"),
    };
    let chat_id = format!("mutator/{chat}/chat-1");
    let seeddesk = fixture.seeddesk_worktree(chat);
    register_repair_chat_with_repositories(
        &fixture.shared,
        &operation_id,
        &chat_id,
        &seeddesk,
        &fixture.base_oid,
        &[],
    )
    .unwrap();
    (operation_id, chat_id, seeddesk)
}

/// The gate builds every repository's apps even when the integration held no work there, so a
/// repair may have to update SeedDesk and all app locks together;
/// the chat's worktree joins from the clone's branch and lands like any other integration.
#[test]
fn a_repair_takes_in_work_in_a_repository_the_integration_held_none_in() {
    let fixture = Fixture::new("repair-joins-repository");
    let (operation_id, chat_id, seeddesk) = validation_repair_in_seeddesk_alone(&fixture, "j1");
    let worktree = fixture.repository_worktree("j1", &fixture.app_base);
    let repaired = commit(
        &worktree,
        "sketchpad/src/main.rs",
        "fn main() { /* builds with SeedDesk again */ }\n",
        "repair the app",
    );
    register_repair_chat_with_repositories(
        &fixture.shared,
        &operation_id,
        &chat_id,
        &seeddesk,
        &fixture.base_oid,
        &[RepositoryWorktree {
            name: NAME.to_owned(),
            worktree: worktree.clone(),
        }],
    )
    .unwrap();
    match &fixture.state().persistent.phase {
        ManagerPhase::RepairingInChat { repositories, .. } => assert_eq!(
            repositories,
            &[RepairRepository {
                name: NAME.to_owned(),
                before_oid: Some(fixture.app_base.clone()),
                target_oid: None,
                resulting_oid: None,
            }],
            "the repository joins the repair where its clone's branch stands"
        ),
        phase => panic!("expected the repair with its chat, found {phase:?}"),
    }

    fixture.accept_repository_repair(&operation_id, &chat_id, &repaired);
    let integration = fixture.integration().unwrap();
    assert_eq!(integration.oid.as_deref(), Some(repaired.as_str()));
    assert_eq!(
        integration.base_oid.as_deref(),
        Some(fixture.app_base.as_str()),
        "the integration starts where the repair began there"
    );
    assert!(fixture.landing_held());
    fixture.validate();
    assert!(matches!(fixture.land(), LandingProgress::Progressed));
    assert_eq!(fixture.clone_head(), repaired);
}

/// Work a repair chat hands back in a repository whose worktree never joined
/// the repair is not dropped while the rest is taken: the result goes back
/// to the chat, saying what to put right, and nothing is integrated.
#[test]
fn a_repair_result_with_work_in_an_unregistered_repository_goes_back_to_the_chat() {
    let fixture = Fixture::new("repair-unregistered-work");
    let (operation_id, chat_id, _) = validation_repair_in_seeddesk_alone(&fixture, "k1");
    let worktree = fixture.repository_worktree("k1", &fixture.app_base);
    let repaired = commit(
        &worktree,
        "sketchpad/src/main.rs",
        "fn main() { /* repaired */ }\n",
        "repair the app",
    );

    fixture.accept_repository_repair(&operation_id, &chat_id, &repaired);
    let repair = find_repair(&fixture.state().persistent.repairs, &operation_id)
        .unwrap()
        .clone();
    assert_eq!(repair.status, RepairStatus::AwaitingEdits);
    assert_eq!(
        repair.notice.as_deref(),
        Some(
            format!(
                "this chat's commit {repaired} in {NAME} is not part of the repair yet, because \
                 the Merge Manager has not taken this chat's worktree in {NAME} into it. That \
                 worktree must build on {base}, where the repair starts in {NAME}: merge {base} \
                 into it if it does not, then run `make check` again. The Mutator adds the \
                 worktree to the repair as soon as it builds on that commit",
                base = fixture.app_base
            )
            .as_str()
        )
    );
    assert_eq!(fixture.integration(), None);
}

/// A conflict's repair names every repository holding integrated work, not
/// only the one that conflicted, so its chat starts on that work wherever it
/// has to change an app as well, and what it hands back there keeps it.
#[test]
fn a_conflict_repair_names_every_repository_holding_integrated_work() {
    let fixture = Fixture::new("conflict-repair-repositories");
    fixture.propose_app_commit(
        "m1",
        "sketchpad/src/main.rs",
        "fn main() { /* integrated */ }\n",
        "integrated app work",
    );
    assert!(matches!(
        fixture.integrate_next(),
        ProposalIntegrationProgress::Progressed
    ));
    let integrated = fixture.integration().unwrap().oid.unwrap();
    let seeddesk = fixture.integration_oid().unwrap();
    {
        let _git_guard = fixture.shared.git_operation.lock().unwrap();
        register_conflict(
            &fixture.shared,
            "seeddesk-conflict",
            GitOperationKind::MergeCanonical,
            None,
            &seeddesk,
            &fixture.base_oid,
        )
        .unwrap();
    }
    match &fixture.state().persistent.phase {
        ManagerPhase::RepairingInChat { repositories, .. } => assert_eq!(
            repositories,
            &[RepairRepository {
                name: NAME.to_owned(),
                before_oid: Some(integrated),
                target_oid: None,
                resulting_oid: None,
            }]
        ),
        phase => panic!("expected the repair with its chat, found {phase:?}"),
    };
}

const CLOSING_LINE: &str = "close";

/// SDScheduler's admin socket, kept by one thread that answers every request
/// as done and keeps its line, until a closing line arrives.
struct AdminSocketStandIn {
    socket: PathBuf,
    thread: thread::JoinHandle<Vec<serde_json::Value>>,
}

impl AdminSocketStandIn {
    #[track_caller]
    fn bind(shared_state: &Path) -> Self {
        let socket = seeddesk_workflow::sdscheduler_ipc::repo_admin_socket_path(shared_state);
        assert!(
            socket.as_os_str().len() < 108,
            "the stand-in's socket path fits a socket address: {}",
            socket.display()
        );
        fs::create_dir_all(socket.parent().unwrap()).unwrap();
        let listener = UnixListener::bind(&socket).unwrap();
        let thread = thread::spawn(move || {
            let mut requests = Vec::new();
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let mut line = String::new();
                if BufReader::new(&stream).read_line(&mut line).is_err() {
                    continue;
                }
                if line.trim_end() == CLOSING_LINE {
                    break;
                }
                if let Ok(request) = serde_json::from_str(line.trim_end()) {
                    requests.push(request);
                }
                // An answer the client no longer waits for is not delivered.
                let _ = (&stream).write_all(b"{\"done\": true}\n");
            }
            requests
        });
        Self { socket, thread }
    }

    /// Every request the manager sent: connections are accepted in the order
    /// they were made, so the closing line comes after all of them.
    #[track_caller]
    fn requests(self) -> Vec<serde_json::Value> {
        let mut closing = UnixStream::connect(&self.socket).unwrap();
        closing
            .write_all(format!("{CLOSING_LINE}\n").as_bytes())
            .unwrap();
        self.thread.join().unwrap()
    }
}

/// Fixture with a SeedDesk-only integration (configured repository gated at clone HEAD) whose
/// stand-in gate runs Python script `gate`
/// in the scratch worktree with `attempt` and `clone` bound.
#[track_caller]
fn validated_with_stand_in_gate(label: &str, gate: &str) -> (Fixture, Vec<serde_json::Value>) {
    let mut fixture = Fixture::new(label);
    let seeddesk = fixture.seeddesk_worktree(label);
    let seeddesk_commit = commit(
        &seeddesk,
        "src/notepad.rs",
        "// application, changed\n",
        "SeedDesk work",
    );
    let (proposal_id, _, _) = submit_proposal(
        &fixture.shared,
        test_submission(
            &format!("mutator/{label}/chat-1"),
            "SeedDesk work",
            &seeddesk,
            &fixture.base_oid,
            &seeddesk_commit,
        ),
    )
    .unwrap();
    approve_unreviewed_proposal(&fixture.shared, &proposal_id.unwrap(), &seeddesk_commit).unwrap();
    assert!(matches!(
        fixture.integrate_next(),
        ProposalIntegrationProgress::Progressed
    ));
    assert!(fixture.integration().is_none(), "no repository work");
    // The gate's outputs lie below `.artifacts/`, which SeedDesk's own
    // checkout ignores.
    let exclude = fixture.repository.path().join(".git/info/exclude");
    fs::create_dir_all(exclude.parent().unwrap()).unwrap();
    seeddesk_atomic_file::write(&exclude, "/.artifacts/\n").unwrap();
    let stand_in = AdminSocketStandIn::bind(&fixture.shared.paths.shared_state_directory);
    let program = format!(
        "import json, os\nfrom pathlib import Path\nattempt = os.environ['{}']\nclone = Path({:?})\n{gate}",
        live_gate::ATTEMPT_ENV,
        fixture.clone.display().to_string(),
    );
    fixture.shared.validation_command.unsandboxed = true;
    fixture.shared.validation_command.program = PathBuf::from("/usr/bin/python3");
    fixture.shared.validation_command.arguments = vec!["-c".into(), program.into()];
    validate_if_needed(&fixture.shared).unwrap();
    let requests = stand_in.requests();
    (fixture, requests)
}

fn declaring(pairs: &str) -> String {
    format!(
        "progress = Path('.artifacts/gate-progress') / attempt\n\
         progress.mkdir(parents=True, exist_ok=True)\n\
         head = os.popen('git rev-parse HEAD').read().strip()\n\
         staged = progress / 'accepted-repositories.json.new'\n\
         staged.write_text(json.dumps({{'version': 1, 'seeddesk': head, 'repositories': {pairs}}}))\n\
         staged.replace(progress / 'accepted-repositories.json')\n"
    )
}

/// Gate runs where SDScheduler's admin socket is hidden and declares accepted commits; the host
/// records only clean configured clones with existing apps,
/// ignoring missing declarations, moved clones, or a FIFO pipe output without blocking on it.
#[test]
fn a_validation_records_only_the_declared_pairs_the_host_confirms() {
    let confirmed = declaring(
        "[{'name': 'our-apps', 'commit': os.popen(f'git -C {clone} rev-parse HEAD').read().strip(), \
          'apps': ['sketchpad', 'no-such-app']}, \
         {'name': 'our-apps', 'commit': '0' * 40, 'apps': ['sketchpad']}, \
         {'name': 'their-apps', 'commit': '0' * 40, 'apps': ['sketchpad']}]",
    );
    let (fixture, requests) = validated_with_stand_in_gate("declared-pairs", &confirmed);
    let integration_oid = fixture.integration_oid().unwrap();
    assert_eq!(
        fixture.state().persistent.integration.validated_oid,
        Some(integration_oid.clone()),
        "the validation passed"
    );
    assert_eq!(
        requests,
        [serde_json::json!({
            "command": "accept-repository",
            "seeddesk": integration_oid,
            "repository": NAME,
            "commit": fixture.app_base,
            "apps": ["sketchpad"],
        })]
    );

    let (fixture, requests) = validated_with_stand_in_gate("no-declaration", "pass\n");
    assert!(fixture
        .state()
        .persistent
        .integration
        .validated_oid
        .is_some());
    assert_eq!(requests, [] as [serde_json::Value; 0]);

    let moved = format!(
        "{confirmed}staged = clone / 'untracked.txt.new'\nstaged.write_text('changed')\n\
         staged.replace(clone / 'untracked.txt')\n"
    );
    let (fixture, requests) = validated_with_stand_in_gate("uncommitted-clone", &moved);
    assert!(fixture
        .state()
        .persistent
        .integration
        .validated_oid
        .is_some());
    assert_eq!(requests, [] as [serde_json::Value; 0]);

    let pipes = "progress = Path('.artifacts/gate-progress') / attempt\n\
                 progress.mkdir(parents=True, exist_ok=True)\n\
                 os.mkfifo(progress / 'checks.json')\n\
                 os.mkfifo(progress / 'accepted-repositories.json')\n";
    let (fixture, requests) = validated_with_stand_in_gate("pipes", pipes);
    assert!(fixture
        .state()
        .persistent
        .integration
        .validated_oid
        .is_some());
    assert_eq!(requests, [] as [serde_json::Value; 0]);
}

/// The gate and the manager read one form, which the example pins.
#[test]
fn the_example_declaration_is_the_form_the_manager_reads() {
    let example = include_str!("accepted_repositories_example.json");
    let seeddesk = "1".repeat(40);
    assert_eq!(
        parse_declaration(example.as_bytes(), &seeddesk),
        Some(vec![DeclaredRepository {
            name: "example-apps".to_owned(),
            commit: "2".repeat(40),
            apps: vec!["clock".to_owned(), "dial".to_owned()],
        }])
    );
    assert_eq!(parse_declaration(example.as_bytes(), &"3".repeat(40)), None);
    let later = example.replace("\"version\": 1", "\"version\": 2");
    assert_eq!(parse_declaration(later.as_bytes(), &seeddesk), None);
}
