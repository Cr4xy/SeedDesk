use super::*;
use crate::canonical_push::{origin_is_official_through, seeddesk_push, PushState, SeedDeskPush};

struct Fixture {
    repository: TempDir,
    remote: TempDir,
    shared: Shared,
    branch: String,
    base: String,
}

impl Fixture {
    #[track_caller]
    fn new() -> Self {
        let fixture = TestManagerFixture::with_git_state("push-state");
        let remote = TempDir::new().unwrap();
        init_bare_repository(remote.path());
        git_success(
            fixture.repo(),
            ["remote", "add", "origin", remote.path().to_str().unwrap()],
            "set remote",
        )
        .unwrap();
        fs::create_dir_all(&fixture.paths().state_directory).unwrap();
        write_push_landed_work(&fixture.shared, true);
        Self {
            repository: fixture.repository,
            remote,
            shared: fixture.shared,
            branch: fixture.branch,
            base: fixture.base_oid,
        }
    }

    #[track_caller]
    fn advance(&self, contents: &str) -> String {
        commit_path(self.repository.path(), "canonical.md", contents, contents)
    }

    #[track_caller]
    fn remote_tip(&self) -> String {
        ref_oid(self.remote.path(), &format!("refs/heads/{}", self.branch))
    }

    #[track_caller]
    fn push(&self, state: &mut PushState, now: u64) {
        state
            .push_with(&self.shared, now, |root, arguments| {
                let mut command = crate::repositories::network_git(root, root);
                command.args(arguments);
                run_supervised_capture(
                    &self.shared,
                    &mut command,
                    NETWORK_GIT_TIMEOUT,
                    "test canonical push",
                )
            })
            .unwrap();
    }
}

#[test]
fn canonical_push_follows_direct_commits_with_dirty_checkout_and_survives_restart() {
    let fixture = Fixture::new();
    let mut state = PushState::load(&fixture.shared).unwrap();
    fixture.push(&mut state, 1);
    assert_eq!(fixture.remote_tip(), fixture.base);
    let advanced = fixture.advance("direct canonical commit");
    // Source publication does not depend on a clean checkout, a landing
    // proposal, or integration being allowed to continue.
    seeddesk_atomic_file::write(fixture.repository.path().join("unsaved.txt"), "local edit")
        .unwrap();
    fixture.shared.lock_state().unwrap().persistent.phase = ManagerPhase::Blocked {
        reason: "unrelated integration failure".to_owned(),
        recovery: "repair integration".to_owned(),
    };
    fixture.push(&mut state, 2);
    assert_eq!(fixture.remote_tip(), advanced);
    let mut restarted = PushState::load(&fixture.shared).unwrap();
    restarted
        .push_with(&fixture.shared, 3, |_, _| {
            panic!("already pushed tip must stay idle")
        })
        .unwrap();
    assert_eq!(
        fs::read_to_string(fixture.repository.path().join("unsaved.txt")).unwrap(),
        "local edit"
    );
}

#[test]
fn canonical_push_retries_failures_after_restart_and_new_tips_bypass_delay() {
    let fixture = Fixture::new();
    let mut state = PushState::load(&fixture.shared).unwrap();
    state
        .push_with(&fixture.shared, 100, |_, _| Err(anyhow!("offline")))
        .unwrap();
    let mut restarted = PushState::load(&fixture.shared).unwrap();
    restarted
        .push_with(&fixture.shared, 101, |_, _| {
            panic!("failed tip waits before retrying")
        })
        .unwrap();
    let retry = 100 + u64::try_from(PUSH_RETRY_INTERVAL.as_millis()).unwrap();
    fixture.push(&mut restarted, retry);
    assert_eq!(fixture.remote_tip(), fixture.base);
    fixture.advance("first new tip");
    restarted
        .push_with(&fixture.shared, retry + 1, |_, _| {
            Ok(failed_git_output("remote refused"))
        })
        .unwrap();
    let newer = fixture.advance("newer tip");
    fixture.push(&mut restarted, retry + 2);
    assert_eq!(fixture.remote_tip(), newer);
}

#[test]
fn canonical_push_records_only_the_exact_tip_sent_when_source_advances_during_push() {
    let fixture = Fixture::new();
    let mut state = PushState::default();
    let mut newer = None;
    state
        .push_with(&fixture.shared, 1, |root, arguments| {
            assert_eq!(
                arguments,
                [
                    "push",
                    "--porcelain",
                    "--quiet",
                    "origin",
                    &format!("{}:refs/heads/{}", fixture.base, fixture.branch)
                ]
            );
            newer = Some(fixture.advance("commit during push"));
            run_git_os(
                root,
                arguments.iter().map(|argument| OsString::from(*argument)),
            )
        })
        .unwrap();
    assert_eq!(fixture.remote_tip(), fixture.base);
    fixture.push(&mut PushState::load(&fixture.shared).unwrap(), 2);
    assert_eq!(fixture.remote_tip(), newer.unwrap());
}

#[test]
fn canonical_push_preserves_divergent_remote_history() {
    let fixture = Fixture::new();
    let mut state = PushState::default();
    fixture.push(&mut state, 1);
    let remote_change = fixture.advance("remote change");
    fixture.push(&mut state, 2);
    // A remote-side commit and an independent local line have both already
    // been made; move only this disposable fixture's local branch back.
    reset_hard(fixture.repository.path(), &fixture.base);
    let local = fixture.advance("local change");
    fixture.push(&mut state, 3);
    assert_eq!(fixture.remote_tip(), remote_change);
    assert_eq!(head_oid(fixture.repository.path()), local);
    let shared = fixture.shared.lock_state().unwrap();
    assert!(
        matches!(&shared.events.get(shared.events.len() - 1).unwrap().kind,
        ManagerEventKind::Diagnostic { message } if message.contains("could not be pushed"))
    );
}

#[test]
fn canonical_push_is_off_until_the_person_turns_it_on() {
    let fixture = Fixture::new();
    let mut state = PushState::load(&fixture.shared).unwrap();
    fs::remove_file(
        fixture
            .shared
            .paths
            .shared_state_directory
            .join(seeddesk_core::vm_slots::MUTATOR_SETTINGS_FILE_NAME),
    )
    .unwrap();
    let advanced = fixture.advance("landed while pushing is off");
    for (now, setting) in [(1, None), (2, Some(false))] {
        if let Some(enabled) = setting {
            write_push_landed_work(&fixture.shared, enabled);
        }
        state
            .push_with(&fixture.shared, now, |_, _| {
                panic!("nothing is pushed while the setting is off")
            })
            .unwrap();
    }
    assert!(
        !fixture
            .shared
            .paths
            .state_directory
            .join("canonical-push.json")
            .exists(),
        "nothing is recorded, so nothing waits to be tried again"
    );
    assert_eq!(seeddesk_push(&fixture.shared), SeedDeskPush::Off);
    write_push_landed_work(&fixture.shared, true);
    assert_eq!(seeddesk_push(&fixture.shared), SeedDeskPush::On);
    fixture.push(&mut state, 3);
    assert_eq!(fixture.remote_tip(), advanced);
}

#[test]
fn canonical_push_never_reaches_the_official_repository_but_reaches_a_fork() {
    let fixture = Fixture::new();
    let root = fixture.repository.path();
    let set_origin = |url: &str| {
        git_success(root, ["remote", "set-url", "origin", url], "set origin").unwrap();
    };
    let mut state = PushState::default();
    for url in [
        "https://github.com/SeedDesk/SeedDesk",
        "https://github.com/SeedDesk/SeedDesk.git",
        "https://github.com/SeedDesk/SeedDesk/",
        "ssh://git@github.com/SeedDesk/SeedDesk",
        "ssh://git@github.com/SeedDesk/SeedDesk.git/",
        "git@github.com:SeedDesk/SeedDesk",
        "git@github.com:SeedDesk/SeedDesk.git",
        "git@GitHub.com:seeddesk/SEEDDESK/",
    ] {
        set_origin(url);
        assert_eq!(
            seeddesk_push(&fixture.shared),
            SeedDeskPush::OfficialRepository,
            "{url}"
        );
        state
            .push_with(&fixture.shared, 1, |_, _| {
                panic!("{url} is the official repository")
            })
            .unwrap();
    }
    // A push address of its own decides where the push goes.
    set_origin("https://github.com/someone/SeedDesk");
    git_success(
        root,
        [
            "remote",
            "set-url",
            "--push",
            "origin",
            "https://github.com/SeedDesk/SeedDesk.git",
        ],
        "set official push address",
    )
    .unwrap();
    assert_eq!(
        seeddesk_push(&fixture.shared),
        SeedDeskPush::OfficialRepository
    );
    // So does Git's address rewriting, which the push itself applies.
    git_success(
        root,
        ["config", "--unset", "remote.origin.pushurl"],
        "drop push address",
    )
    .unwrap();
    set_origin("official:SeedDesk/SeedDesk");
    git_success(
        root,
        ["config", "url.https://github.com/.insteadOf", "official:"],
        "rewrite",
    )
    .unwrap();
    assert_eq!(
        seeddesk_push(&fixture.shared),
        SeedDeskPush::OfficialRepository
    );
    git_success(
        root,
        ["config", "--unset", "url.https://github.com/.insteadOf"],
        "stop rewriting",
    )
    .unwrap();
    // A rule in the person's global configuration rewrites the push too.
    let global = TempDir::new().unwrap();
    let rules = global.path().join("gitconfig");
    seeddesk_atomic_file::write(
        &rules,
        "[url \"https://github.com/SeedDesk/\"]\n\tinsteadOf = sd:\n",
    )
    .unwrap();
    set_origin("sd:SeedDesk.git");
    for (configuration, official) in [(Path::new("/dev/null"), false), (&*rules, true)] {
        let mut git = crate::repositories::network_git(root, root);
        git.env("GIT_CONFIG_GLOBAL", configuration)
            .env("GIT_CONFIG_NOSYSTEM", "1");
        assert_eq!(
            origin_is_official_through(git),
            official,
            "{configuration:?}"
        );
    }

    for url in [
        "https://github.com/someone/SeedDesk",
        "git@github.com:someone/SeedDesk.git",
    ] {
        set_origin(url);
        assert_eq!(seeddesk_push(&fixture.shared), SeedDeskPush::On, "{url}");
        let mut pushed = false;
        PushState::default()
            .push_with(&fixture.shared, 2, |_, arguments| {
                assert_eq!(
                    &arguments[..4],
                    ["push", "--porcelain", "--quiet", "origin"]
                );
                pushed = true;
                Ok(succeeded_git_output())
            })
            .unwrap();
        assert!(pushed, "{url} is somebody's fork");
    }
}
