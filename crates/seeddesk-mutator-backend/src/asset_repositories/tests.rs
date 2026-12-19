//! The keeper against real repositories: bare repositories in a temporary
//! directory, reached through `file://` addresses, with a temporary home for
//! the configuration and the store. Every pass is given the time it runs at,
//! so whether a fetch or a retry is due depends on nothing but the test.

use super::*;
use crate::test_git::{git_dir_with_input, git_in, init_bare_repo};
use seeddesk_asset_repositories::holds::{Binding, HoldKind};
use seeddesk_asset_repositories::RepositoryTrust;
use std::path::PathBuf;

pub(super) const START: u64 = 1_000_000;

fn interval_ms() -> u64 {
    u64::try_from(FETCH_INTERVAL.as_millis()).unwrap()
}

pub(super) struct Fixture {
    pub(super) _directory: tempfile::TempDir,
    pub(super) remotes: PathBuf,
    pub(super) locations: Locations,
}

pub(super) fn fixture() -> Fixture {
    let directory = tempfile::tempdir().unwrap();
    let remotes = directory.path().join("remotes");
    fs::create_dir_all(&remotes).unwrap();
    let locations = Locations::under_home(&directory.path().join("home"));
    Fixture {
        _directory: directory,
        remotes,
        locations,
    }
}

/// Git for setting a remote up, away from any configuration of this machine.
#[track_caller]
pub(super) fn setup_git(git_dir: &Path, arguments: &[&str], input: Option<&str>) -> String {
    git_dir_with_input(git_dir, arguments, input)
}

#[track_caller]
pub(super) fn empty_remote(fixture: &Fixture, name: &str) -> (PathBuf, String) {
    let path = fixture.remotes.join(format!("{name}.git"));
    let url = init_bare_repo(&path, "trunk");
    (path, url)
}

/// Build a nested Git tree object from `(relative_path, content)` entries and
/// commit it onto `branch` of `remote` (with explicit parent when
/// `explicit_parent` is `Some`, or the branch's current tip when `None`).
#[track_caller]
pub(super) fn commit_tree_with_parent(
    remote: &Path,
    branch: &str,
    explicit_parent: Option<Option<&str>>,
    files: &[(&str, &str)],
) -> String {
    use std::collections::BTreeMap;

    #[derive(Default)]
    struct Node {
        files: BTreeMap<String, String>,
        dirs: BTreeMap<String, Node>,
    }

    fn insert(node: &mut Node, parts: &[&str], blob: String) {
        if parts.len() == 1 {
            node.files.insert(parts[0].to_owned(), blob);
        } else {
            let child = node.dirs.entry(parts[0].to_owned()).or_default();
            insert(child, &parts[1..], blob);
        }
    }

    fn write_tree(remote: &Path, node: &Node) -> String {
        let mut lines = String::new();
        for (name, blob) in &node.files {
            lines.push_str(&format!("100644 blob {blob}\t{name}\n"));
        }
        for (name, dir) in &node.dirs {
            let sub = write_tree(remote, dir);
            lines.push_str(&format!("040000 tree {sub}\t{name}\n"));
        }
        setup_git(remote, &["mktree"], Some(&lines))
    }

    let mut root = Node::default();
    for (path, content) in files {
        let blob = setup_git(remote, &["hash-object", "-w", "--stdin"], Some(content));
        let parts: Vec<&str> = path.split('/').collect();
        insert(&mut root, &parts, blob);
    }
    let tree = write_tree(remote, &root);
    let reference = format!("refs/heads/{branch}");
    let parent = match explicit_parent {
        Some(parent) => parent.map(str::to_owned),
        None => {
            let existing = Command::new("git")
                .arg("--git-dir")
                .arg(remote)
                .args(["rev-parse", "--quiet", "--verify", &reference])
                .output()
                .unwrap();
            let text = String::from_utf8(existing.stdout)
                .unwrap()
                .trim()
                .to_owned();
            (!text.is_empty()).then_some(text)
        }
    };
    let mut arguments = vec!["commit-tree", tree.as_str(), "-m", "tree change"];
    if let Some(parent) = parent.as_deref() {
        arguments.extend(["-p", parent]);
    }
    let commit = setup_git(remote, &arguments, None);
    setup_git(remote, &["update-ref", &reference, &commit], None);
    commit
}

#[track_caller]
pub(super) fn commit_trunk(remote: &Path, files: &[(&str, &str)]) -> String {
    commit_tree_with_parent(remote, "trunk", None, files)
}

#[track_caller]
fn commit(remote: &Path, branch: &str, file: &str, content: &str) -> String {
    commit_tree_with_parent(remote, branch, None, &[(file, content)])
}

#[track_caller]
fn rewrite_branch(
    remote: &Path,
    branch: &str,
    parent: Option<&str>,
    file: &str,
    content: &str,
) -> String {
    commit_tree_with_parent(remote, branch, Some(parent), &[(file, content)])
}

#[track_caller]
pub(super) fn mark_clone_ready(locations: &Locations, name: &RepositoryName, url: &str) {
    status::update(locations, |recorded| {
        recorded.repositories.insert(
            name.clone(),
            RepositoryStatus::new(url, CloneState::Ready, 1),
        );
    })
    .unwrap();
}

#[track_caller]
pub(super) fn report_of(
    locations: &Locations,
    name: &RepositoryName,
    kind: &str,
) -> Option<status::Report> {
    status::read(locations)
        .unwrap()
        .repositories
        .get(name)
        .and_then(|known| known.reports.get(kind).cloned())
}

#[track_caller]
pub(super) fn repo_report(
    locations: &Locations,
    name: &RepositoryName,
    kind: &str,
) -> Option<status::Report> {
    status::read(locations).unwrap().repositories[name]
        .reports
        .get(kind)
        .cloned()
}

#[track_caller]
pub(super) fn assert_logged_reason(trust: RepositoryTrust, line: &str, marker: &str, detail: &str) {
    match trust {
        RepositoryTrust::External => {
            assert_eq!(outside_text(line, "reason", marker).0, detail);
        }
        RepositoryTrust::CoDev => assert!(
            line.ends_with(&format!(
                " reason={}\n",
                serde_json::to_string(detail).unwrap()
            )),
            "{line}"
        ),
    }
}

#[track_caller]
pub(super) fn approve_from_clone(
    locations: &Locations,
    name: &RepositoryName,
    commit: &str,
    now: u64,
) {
    let clone = locations.clone_directory(name);
    let source = committed_assets::Committed::open(locations, &clone, commit).unwrap();
    let profile = capabilities::inspect_repository_risk(&source).unwrap();
    assert!(configuration::approve_commit_with_profile(
        locations,
        name,
        commit,
        &profile,
        &Default::default(),
        now
    )
    .unwrap());
}

pub(super) fn app_manifest(id: &str, title: &str, extra: &str) -> String {
    format!(
        "schema = 1\n\
         id = \"{id}\"\n\
         title = \"{title}\"\n\
         description = \"Test app\"\n\
         keywords = [\"test\"]\n\
         binary = \"seeddesk-app-{id}\"\n\
         width = 640\n\
         height = 480\n\
         {extra}"
    )
}

const THEME_MANIFEST: &str = "schema = 1\nkind = 'theme'\nfile = 'theme.json'\n";

#[track_caller]
fn write_configuration(locations: &Locations, configuration: &Configuration) {
    seeddesk_atomic_file::write(
        locations.configuration(),
        configuration::render(configuration),
    )
    .unwrap();
}

fn codev_entry(name: &RepositoryName, url: impl Into<String>) -> RepositoryEntry {
    RepositoryEntry {
        name: name.clone(),
        url: url.into(),
        branch: None,
        trust: RepositoryTrust::CoDev,
        approved_commit: None,
    }
}

#[track_caller]
fn seeded_remote(
    fixture: &Fixture,
    remote_name: &str,
    content: &str,
) -> (PathBuf, String, String, RepositoryName) {
    let (remote, url) = empty_remote(fixture, remote_name);
    let first = commit(&remote, "trunk", "file", content);
    let name = add(fixture, &url, None);
    (remote, url, first, name)
}

#[track_caller]
fn cloned_remote(
    fixture: &Fixture,
    remote_name: &str,
    content: &str,
) -> (PathBuf, String, String, RepositoryName) {
    let (remote, url, first, name) = seeded_remote(fixture, remote_name, content);
    keep_clones(&fixture.locations, None, START);
    (remote, url, first, name)
}

#[track_caller]
fn seeded_apps(fixture: &Fixture, content: &str) -> (PathBuf, String, String, RepositoryName) {
    seeded_remote(fixture, "apps", content)
}

#[track_caller]
fn cloned_apps(fixture: &Fixture, content: &str) -> (PathBuf, String, String, RepositoryName) {
    cloned_remote(fixture, "apps", content)
}

#[track_caller]
pub(super) fn add(fixture: &Fixture, url: &str, branch: Option<&str>) -> RepositoryName {
    configuration::add(&fixture.locations, url, branch)
        .unwrap()
        .name
}

#[track_caller]
pub(super) fn state_of(fixture: &Fixture, name: &RepositoryName) -> Option<RepositoryStatus> {
    status::read(&fixture.locations)
        .unwrap()
        .repositories
        .get(name)
        .cloned()
}

#[track_caller]
fn clone_git(fixture: &Fixture, name: &RepositoryName, arguments: &[&str]) -> String {
    git_in(&fixture.locations.clone_directory(name), arguments)
}

/// The lines `event` starts that hold `marker`, which other tests of the
/// process must not log, oldest first.
pub(super) fn logged(event: &str, marker: &str) -> Vec<String> {
    crate::recorded_diagnostics()
        .into_iter()
        .filter(|line| line.starts_with(event) && line.contains(marker))
        .collect()
}

/// The text and whole length the value of `key` in `line` holds, which must
/// be an external repository's text and the only place `marker` stands in
/// the line, itself one line.
pub(super) fn outside_text(line: &str, key: &str, marker: &str) -> (String, u64) {
    let start = line.find(&format!(" {key}=")).unwrap() + key.len() + 2;
    let mut values = serde_json::Deserializer::from_str(&line[start..])
        .into_iter::<serde_json::Map<String, serde_json::Value>>();
    let value = values.next().unwrap().unwrap();
    let rest = &line[start + values.byte_offset()..];
    assert!(rest.starts_with([' ', '\n']), "{line}");
    assert_eq!(line.matches('\n').count(), 1, "{line}");
    assert!(!line[..start].contains(marker), "{line}");
    assert!(!rest.contains(marker), "{line}");
    assert_eq!(value.len(), 2, "{line}");
    let text = value["external_repository_text"].as_str().unwrap();
    assert!(text.contains(marker), "{line}");
    (text.to_owned(), value["bytes"].as_u64().unwrap())
}

fn staging_is_empty(fixture: &Fixture) -> bool {
    match fs::read_dir(fixture.locations.staging()) {
        Ok(mut entries) => entries.next().is_none(),
        Err(_) => true,
    }
}

#[test]
fn a_listed_repository_is_cloned_on_its_default_branch_and_reported_ready() {
    let fixture = fixture();
    let (remote, url) = empty_remote(&fixture, "our-apps");
    let first = commit(&remote, "trunk", "seeddesk-app.toml", "id = \"x\"\n");
    let name = add(&fixture, &url, None);
    assert_eq!(name.as_str(), "our-apps");

    let pass = keep_clones(&fixture.locations, None, START);

    let clone = fixture.locations.clone_directory(&name);
    assert_eq!(
        fs::read_to_string(clone.join("seeddesk-app.toml")).unwrap(),
        "id = \"x\"\n",
        "the clone has its branch checked out"
    );
    let ready = state_of(&fixture, &name).unwrap();
    assert_eq!(ready.state, CloneState::Ready);
    assert_eq!(ready.url, url);
    assert_eq!(ready.branch.as_deref(), Some("trunk"));
    assert_eq!(ready.head.as_deref(), Some(first.as_str()));
    assert_eq!(ready.upstream.as_deref(), Some(first.as_str()));
    assert_eq!(ready.fetched_unix_ms, Some(START));
    assert_eq!(pass.next_look, FETCH_INTERVAL);
    assert_eq!(
        clone_git(
            &fixture,
            &name,
            &["rev-parse", "--abbrev-ref", "@{upstream}"]
        ),
        "origin/trunk"
    );
    assert!(staging_is_empty(&fixture));
}

#[test]
fn a_listed_branch_is_checked_out_instead_of_the_default_one() {
    let fixture = fixture();
    let (remote, url) = empty_remote(&fixture, "apps");
    commit(&remote, "trunk", "which", "trunk\n");
    let next = commit(&remote, "next", "which", "next\n");
    let name = add(&fixture, &url, Some("next"));

    keep_clones(&fixture.locations, None, START);

    let clone = fixture.locations.clone_directory(&name);
    assert_eq!(fs::read_to_string(clone.join("which")).unwrap(), "next\n");
    assert_eq!(
        clone_git(&fixture, &name, &["branch", "--format=%(refname:short)"]),
        "next",
        "only the listed branch is kept"
    );
    let ready = state_of(&fixture, &name).unwrap();
    assert_eq!(ready.branch.as_deref(), Some("next"));
    assert_eq!(ready.head.as_deref(), Some(next.as_str()));
}

#[test]
fn an_empty_repository_is_cloned_onto_its_unborn_branch_and_later_fetched_beside_it() {
    let fixture = fixture();
    let (_, default_url) = empty_remote(&fixture, "fresh");
    let (named, named_url) = empty_remote(&fixture, "named");
    let fresh = add(&fixture, &default_url, None);
    let listed = add(&fixture, &named_url, Some("apps"));

    keep_clones(&fixture.locations, None, START);

    let unborn = state_of(&fixture, &fresh).unwrap();
    assert_eq!(unborn.state, CloneState::Ready);
    assert_eq!(
        unborn.branch.as_deref(),
        Some("trunk"),
        "the repository's own HEAD names the branch"
    );
    assert_eq!(
        (unborn.head.as_deref(), unborn.upstream.as_deref()),
        (None, None)
    );
    let listed_status = state_of(&fixture, &listed).unwrap();
    assert_eq!(listed_status.branch.as_deref(), Some("apps"));
    assert_eq!(
        clone_git(&fixture, &listed, &["config", "branch.apps.merge"]),
        "refs/heads/apps",
        "the unborn branch follows the same branch of the repository"
    );

    let pushed = commit(&named, "apps", "a", "a\n");
    keep_clones(&fixture.locations, None, START + interval_ms());
    let fetched = state_of(&fixture, &listed).unwrap();
    assert_eq!(fetched.state, CloneState::Ready);
    assert_eq!(fetched.upstream.as_deref(), Some(pushed.as_str()));
    assert_eq!(
        fetched.head, None,
        "only a landing or a remote merge moves a clone's branch"
    );
}

#[test]
fn a_fetch_brings_new_commits_beside_the_branch_when_due_and_never_moves_it() {
    let fixture = fixture();
    let (remote, _url, first, name) = cloned_apps(&fixture, "one\n");
    let second = commit(&remote, "trunk", "file", "two\n");

    let early = keep_clones(&fixture.locations, None, START + 1);
    assert_eq!(
        state_of(&fixture, &name).unwrap().upstream.as_deref(),
        Some(first.as_str()),
        "nothing is fetched before it is due"
    );
    assert_eq!(early.next_look, FETCH_INTERVAL - Duration::from_millis(1));

    keep_clones(&fixture.locations, None, START + interval_ms());
    let fetched = state_of(&fixture, &name).unwrap();
    assert_eq!(fetched.upstream.as_deref(), Some(second.as_str()));
    assert_eq!(fetched.head.as_deref(), Some(first.as_str()));
    assert_eq!(fetched.fetched_unix_ms, Some(START + interval_ms()));
    assert_eq!(
        fs::read_to_string(fixture.locations.clone_directory(&name).join("file")).unwrap(),
        "one\n",
        "the checked-out files are not moved by a fetch"
    );
}

#[test]
fn a_clone_that_fails_is_a_status_and_is_tried_again_only_when_due() {
    let fixture = fixture();
    let missing = fixture.remotes.join("later.git");
    let url = format!("file://{}", missing.display());
    let name = add(&fixture, &url, None);

    keep_clones(&fixture.locations, None, START);
    let failed = state_of(&fixture, &name).unwrap();
    assert_eq!(failed.state, CloneState::CloneFailed);
    assert!(
        failed
            .message
            .as_deref()
            .unwrap()
            .contains("could not be cloned"),
        "{failed:?}"
    );
    assert!(failed.detail.is_some(), "what Git said is kept");
    assert!(!fixture.locations.clone_directory(&name).exists());
    assert!(staging_is_empty(&fixture), "an unfinished clone is removed");

    let pass = keep_clones(&fixture.locations, None, START + 5);
    assert_eq!(
        state_of(&fixture, &name).unwrap(),
        failed,
        "not tried again yet"
    );
    assert_eq!(pass.next_look, FETCH_INTERVAL - Duration::from_millis(5));

    let (remote, _) = empty_remote(&fixture, "later");
    commit(&remote, "trunk", "file", "here\n");
    keep_clones(&fixture.locations, None, START + interval_ms());
    assert_eq!(state_of(&fixture, &name).unwrap().state, CloneState::Ready);
}

#[test]
fn only_an_external_repositorys_text_is_logged_as_outside_text() {
    let said = "fatal: marker\" name=other\nasset_repositories_clone_ready name=apps";
    for trust in [RepositoryTrust::External, RepositoryTrust::CoDev] {
        log(format!("said_test reason={}", repository_text(trust, said)));
    }
    let [external, co_dev] = logged("said_test", "marker").try_into().unwrap();
    assert_eq!(
        outside_text(&external, "reason", "marker"),
        (said.to_owned(), said.len() as u64)
    );
    assert_eq!(
        co_dev,
        format!(
            "said_test reason={}\n",
            serde_json::to_string(said).unwrap()
        )
    );

    // What is kept ends at a character, and the whole length stays told.
    let long = format!("marker{}", "é".repeat(4096));
    log(format!(
        "said_test reason={}",
        repository_text(RepositoryTrust::External, &long)
    ));
    let cut = logged("said_test", "marker").pop().unwrap();
    let (text, bytes) = outside_text(&cut, "reason", "marker");
    assert_eq!(text, long[..4096]);
    assert_eq!(bytes, long.len() as u64);

    // A sign-in the cut falls into is taken out before it.
    let signed = format!(
        "marker{} https://me:hunter2@example.invalid/",
        "x".repeat(4096 - 25)
    );
    log(format!(
        "said_test reason={}",
        repository_text(RepositoryTrust::External, &signed)
    ));
    let line = logged("said_test", "marker").pop().unwrap();
    let (text, bytes) = outside_text(&line, "reason", "marker");
    assert!(!text.contains("hunter"), "{text}");
    assert_eq!(bytes, signed.len() as u64);
}

#[test]
fn a_failed_clone_or_fetch_logs_its_class_and_git_status_beside_what_git_said() {
    for trust in [RepositoryTrust::External, RepositoryTrust::CoDev] {
        let fixture = fixture();
        let listed = |url: &str| {
            configuration::add_with_trust(&fixture.locations, url, None, trust)
                .unwrap()
                .name
        };
        let check = |event: &str, name: &RepositoryName, marker: &str| {
            let [line] = logged(event, marker).try_into().unwrap();
            assert!(
                line.starts_with(&format!(
                    "{event} name={name} class=git_failed exit=128 reason="
                )),
                "{line}"
            );
            let detail = state_of(&fixture, name).unwrap().detail.unwrap();
            assert!(detail.contains(marker), "the page keeps what Git said");
            assert_logged_reason(trust, &line, marker, &detail);
        };

        let (remote, url) = empty_remote(&fixture, &format!("fetch-marker-{trust:?}"));
        commit(&remote, "trunk", "file", "x\n");
        let name = listed(&url);
        keep_clones(&fixture.locations, None, START);
        fs::rename(&remote, fixture.remotes.join("moved.git")).unwrap();
        keep_clones(&fixture.locations, None, START + interval_ms());
        check(
            "asset_repositories_fetch_failed",
            &name,
            &format!("remotes/fetch-marker-{trust:?}"),
        );

        let missing = fixture.remotes.join(format!("clone-marker-{trust:?}.git"));
        let name = listed(&format!("file://{}", missing.display()));
        keep_clones(&fixture.locations, None, START + interval_ms() + 1);
        check(
            "asset_repositories_clone_failed",
            &name,
            &format!("remotes/clone-marker-{trust:?}"),
        );
    }
}

#[test]
fn a_saved_address_seeddesk_no_longer_reaches_is_paused_and_never_handed_to_git() {
    let fixture = fixture();
    let locations = &fixture.locations;
    let (_remote, url, _first, kept) = cloned_remote(&fixture, "kept", "x\n");
    assert_eq!(state_of(&fixture, &kept).unwrap().state, CloneState::Ready);

    // A list an earlier SeedDesk accepted: the clone's repository now at an
    // unencrypted address, and one never cloned whose address holds a
    // password Git would have put on a command line.
    let plain = "http://example.invalid/kept.git";
    let ftp = RepositoryName::parse("ftp").unwrap();
    write_configuration(
        locations,
        &Configuration {
            repositories: vec![
                codev_entry(&kept, plain),
                codev_entry(&ftp, format!("ftp://me:{TOKEN}@example.invalid/ftp.git")),
            ],
        },
    );

    let pass = keep_clones(locations, None, START + 2 * interval_ms());
    assert_eq!(pass.next_look, FETCH_INTERVAL);
    assert_eq!(
        origin_of(&locations.clone_directory(&kept)),
        url,
        "the refused address was never written to the clone"
    );
    assert!(
        !locations.clone_directory(&ftp).exists(),
        "nothing was cloned"
    );
    assert!(staging_is_empty(&fixture));
    for (name, state, said) in [
        (
            &kept,
            CloneState::FetchFailed,
            "“http://” addresses are not encrypted",
        ),
        (
            &ftp,
            CloneState::CloneFailed,
            "“ftp://” addresses are not encrypted",
        ),
    ] {
        let recorded = state_of(&fixture, name).unwrap();
        assert_eq!(recorded.state, state, "{name}");
        let message = recorded.message.as_deref().unwrap();
        assert!(
            message.starts_with("SeedDesk does not reach this repository at its saved address."),
            "{message}"
        );
        assert!(message.contains(said), "{message}");
        assert!(message.contains("add it again"), "{message}");
        assert!(!recorded.url.contains(TOKEN), "{}", recorded.url);
    }
    let status = fs::read_to_string(locations.status_file()).unwrap();
    assert!(!status.contains(TOKEN), "{status}");
}

#[test]
fn a_remote_command_uses_no_transport_seeddesk_refuses_whatever_git_would_allow() {
    let fixture = fixture();
    let entry = codev_entry(
        &RepositoryName::parse("apps").unwrap(),
        "https://example.invalid/apps.git",
    );
    for (address, transport) in [
        ("ftp://127.0.0.1:9/apps.git", "ftp"),
        ("http://127.0.0.1:9/apps.git", "http"),
        ("fake::127.0.0.1/apps.git", "fake"),
    ] {
        let Err(failure) = remote_git(
            &fixture.locations,
            &entry,
            None,
            ["ls-remote", address].map(OsStr::new),
            LOCAL_GIT_TIMEOUT,
        ) else {
            panic!("{address} was reached");
        };
        assert!(
            failure
                .detail
                .contains(&format!("transport '{transport}' not allowed")),
            "{address}: {}",
            failure.detail
        );
        assert_eq!(failure.redirect, None, "{address}");
    }
}

#[test]
fn a_refused_redirect_is_what_the_page_says_with_its_target() {
    let redirected = RemoteFailure {
        detail: "fatal: unable to access 'https://example.invalid/apps/': The requested URL returned error: 301".to_owned(),
        exit: Some(128),
        redirect: Some("https://example.invalid/apps.git".to_owned()),
        keyring_locked: false,
    }
    .explained("The repository could not be cloned.");
    assert_eq!(
        redirected.message,
        remote::redirect_message("https://example.invalid/apps.git")
    );
    assert!(redirected.detail.as_ref().unwrap().contains("301"));
    let plain = RemoteFailure {
        detail: "fatal: repository not found".to_owned(),
        exit: Some(128),
        redirect: None,
        keyring_locked: false,
    }
    .explained("The repository could not be cloned.");
    assert_eq!(redirected.kind(), "class=redirect exit=128");
    assert_eq!(plain.kind(), "class=git_failed exit=128");
    assert_eq!(plain.message, "The repository could not be cloned.");
}

#[test]
fn a_missing_branch_is_reported_by_its_name() {
    let fixture = fixture();
    let (remote, url) = empty_remote(&fixture, "apps");
    commit(&remote, "trunk", "file", "x\n");
    let name = add(&fixture, &url, Some("nope"));

    keep_clones(&fixture.locations, None, START);

    let failed = state_of(&fixture, &name).unwrap();
    assert_eq!(failed.state, CloneState::CloneFailed);
    assert!(
        failed.message.as_deref().unwrap().contains("“nope”"),
        "{failed:?}"
    );
    assert!(!fixture.locations.clone_directory(&name).exists());
}

#[test]
fn a_fetch_that_fails_keeps_the_clone_and_says_it_may_be_behind() {
    let fixture = fixture();
    let (remote, _url, first, name) = cloned_apps(&fixture, "x\n");
    fs::remove_dir_all(&remote).unwrap();

    keep_clones(&fixture.locations, None, START + interval_ms());

    let failed = state_of(&fixture, &name).unwrap();
    assert_eq!(failed.state, CloneState::FetchFailed);
    assert!(failed.message.as_deref().unwrap().contains("may be behind"));
    assert_eq!(failed.head.as_deref(), Some(first.as_str()));
    assert!(fixture
        .locations
        .clone_directory(&name)
        .join("file")
        .exists());
}

#[test]
fn a_removed_repository_is_retired_once_nothing_holds_its_clone() {
    let fixture = fixture();
    let (_remote, _url, _first, name) = cloned_apps(&fixture, "x\n");
    let clone = fixture.locations.clone_directory(&name);
    assert_eq!(
        holds::hold(
            &fixture.locations,
            &name,
            HoldKind::ChatWorktree,
            "chat-1",
            Binding::Durable,
            START
        )
        .unwrap(),
        holds::HoldOutcome::Held
    );
    assert!(configuration::remove(&fixture.locations, &name).unwrap());

    keep_clones(&fixture.locations, None, START + 1);
    let kept = state_of(&fixture, &name).unwrap();
    assert_eq!(kept.state, CloneState::Retiring);
    assert!(kept
        .message
        .as_deref()
        .unwrap()
        .contains("one thing still uses it"));
    assert!(clone.join("file").exists());

    holds::release(&fixture.locations, &name, HoldKind::ChatWorktree, "chat-1").unwrap();
    keep_clones(&fixture.locations, None, START + 2);
    assert!(!clone.exists());
    assert_eq!(state_of(&fixture, &name), None);
    assert!(staging_is_empty(&fixture));
}

/// A removed repository whose clone holds commits its remote never received
/// keeps the clone, and says why, until the person confirms deleting them;
/// a commit landing after that confirmation keeps it again.
#[test]
fn a_removed_repositorys_clone_with_work_only_it_holds_waits_for_the_persons_confirmation() {
    let fixture = fixture();
    let (_remote, _url, _first, name) = cloned_apps(&fixture, "x\n");
    let clone = fixture.locations.clone_directory(&name);
    git_in(
        &clone,
        &["commit", "--quiet", "--allow-empty", "-m", "landed"],
    );
    assert!(configuration::remove(&fixture.locations, &name).unwrap());

    keep_clones(&fixture.locations, None, START + 1);
    let kept = state_of(&fixture, &name).unwrap();
    assert_eq!(kept.state, CloneState::Retiring);
    assert_eq!(
        kept.message, None,
        "Settings says why, in the person's language"
    );
    assert!(clone.join("file").exists());
    let refused = local_work::read(&fixture.locations, &name)
        .unwrap()
        .refused
        .unwrap();
    assert_eq!(refused.commits, 1);

    local_work::confirm(&fixture.locations, &name, &refused.tips).unwrap();
    git_in(
        &clone,
        &["commit", "--quiet", "--allow-empty", "-m", "landed later"],
    );
    keep_clones(&fixture.locations, None, START + 2 + interval_ms());
    assert!(clone.exists());
    let refused = local_work::read(&fixture.locations, &name)
        .unwrap()
        .refused
        .unwrap();
    assert_eq!(refused.commits, 2, "every commit the deletion takes");
    local_work::confirm(&fixture.locations, &name, &refused.tips).unwrap();
    keep_clones(&fixture.locations, None, START + 3 + 2 * interval_ms());
    assert!(!clone.exists());
    assert_eq!(state_of(&fixture, &name), None);
    assert_eq!(local_work::read(&fixture.locations, &name), None);
    assert!(staging_is_empty(&fixture));
}

#[test]
fn a_repository_added_again_while_its_clone_is_kept_takes_it_back() {
    let fixture = fixture();
    let (_remote, url, _first, name) = cloned_apps(&fixture, "x\n");
    holds::hold(
        &fixture.locations,
        &name,
        HoldKind::Landing,
        "landing",
        Binding::Durable,
        START,
    )
    .unwrap();
    configuration::remove(&fixture.locations, &name).unwrap();
    keep_clones(&fixture.locations, None, START + 1);
    assert_eq!(
        state_of(&fixture, &name).unwrap().state,
        CloneState::Retiring
    );

    assert_eq!(add(&fixture, &url, None), name);
    keep_clones(&fixture.locations, None, START + 2);
    let back = state_of(&fixture, &name).unwrap();
    assert_eq!(back.state, CloneState::Ready);
    assert_eq!(back.fetched_unix_ms, Some(START + 2));
}

#[test]
fn an_unreadable_configuration_retires_nothing() {
    let fixture = fixture();
    let (_remote, _url, _first, name) = cloned_apps(&fixture, "x\n");
    seeddesk_atomic_file::write(fixture.locations.configuration(), "{ typo").unwrap();

    keep_clones(&fixture.locations, None, START + interval_ms());

    assert!(fixture
        .locations
        .clone_directory(&name)
        .join("file")
        .exists());
    assert_eq!(state_of(&fixture, &name).unwrap().state, CloneState::Ready);
}

#[test]
fn a_clone_another_program_is_busy_with_is_left_to_it() {
    let fixture = fixture();
    let (_remote, _url, _first, name) = seeded_apps(&fixture, "x\n");
    let busy = lock::acquire(
        &lock::clone_lock(&fixture.locations, &name),
        LockPurpose::CloneMaintenance,
        Wait::No,
    )
    .unwrap()
    .unwrap();

    let pass = keep_clones(&fixture.locations, None, START);
    assert_eq!(pass.next_look, BUSY_RETRY);
    assert!(!fixture.locations.clone_directory(&name).exists());
    assert_eq!(state_of(&fixture, &name), None);

    drop(busy);
    keep_clones(&fixture.locations, None, START + 1);
    assert_eq!(state_of(&fixture, &name).unwrap().state, CloneState::Ready);
}

#[test]
fn a_changed_address_is_followed_and_a_changed_branch_is_refused() {
    let fixture = fixture();
    let (remote, _url, _first, name) = cloned_apps(&fixture, "x\n");
    let moved = fixture.remotes.join("moved.git");
    fs::rename(&remote, &moved).unwrap();
    let moved_url = format!("file://{}", moved.display());
    let mut listed = configuration::read(&fixture.locations).unwrap();
    listed.repositories[0].url.clone_from(&moved_url);
    write_configuration(&fixture.locations, &listed);

    keep_clones(&fixture.locations, None, START + 1);
    let followed = state_of(&fixture, &name).unwrap();
    assert_eq!(followed.state, CloneState::Ready, "{followed:?}");
    assert_eq!(followed.url, moved_url);
    assert_eq!(
        clone_git(&fixture, &name, &["remote", "get-url", "origin"]),
        moved_url
    );

    listed.repositories[0].url.clone_from(&moved_url);
    listed.repositories[0].branch = Some("other".to_owned());
    write_configuration(&fixture.locations, &listed);
    keep_clones(&fixture.locations, None, START + 2);
    let refused = state_of(&fixture, &name).unwrap();
    assert_eq!(refused.state, CloneState::CloneFailed);
    assert!(
        refused.message.as_deref().unwrap().contains("“other”"),
        "{refused:?}"
    );
    assert!(fixture
        .locations
        .clone_directory(&name)
        .join("file")
        .exists());
}

#[test]
fn a_folder_in_the_store_that_is_no_clone_is_never_retired() {
    let fixture = fixture();
    let notes = fixture.locations.store().join("notes");
    fs::create_dir_all(&notes).unwrap();
    seeddesk_atomic_file::write(notes.join("keep"), "mine").unwrap();

    keep_clones(&fixture.locations, None, START);

    assert!(notes.join("keep").exists());
}

#[test]
fn what_an_earlier_pass_left_in_staging_is_swept() {
    let fixture = fixture();
    let (_remote, _url, _first, name) = seeded_apps(&fixture, "x\n");
    let unfinished = holds::staging_path(&fixture.locations, "clone", &name).unwrap();
    fs::create_dir_all(unfinished.join(".git")).unwrap();
    let other = RepositoryName::parse("gone").unwrap();
    let retired = holds::staging_path(&fixture.locations, "retired", &other).unwrap();
    fs::create_dir_all(&retired).unwrap();

    keep_clones(&fixture.locations, None, START);

    assert!(staging_is_empty(&fixture));
    assert_eq!(state_of(&fixture, &name).unwrap().state, CloneState::Ready);
}

#[test]
fn every_lock_record_is_one_the_root_diagnostics_read() {
    let fixture = fixture();
    let name = RepositoryName::parse("apps").unwrap();
    let builder = super::builder::BuilderPaths::of(&fixture._directory.path().join("common"));
    for (path, purpose) in [
        (
            lock::configuration_lock(&fixture.locations),
            LockPurpose::ConfigurationWrite,
        ),
        (
            lock::status_lock(&fixture.locations),
            LockPurpose::StatusWrite,
        ),
        (
            lock::clone_lock(&fixture.locations, &name),
            LockPurpose::CloneMaintenance,
        ),
        (
            lock::holds_lock(&fixture.locations, &name),
            LockPurpose::HoldsChange,
        ),
        (
            lock::installation_lock(&fixture.locations),
            LockPurpose::Installation,
        ),
        (builder.lock(), LockPurpose::Builder),
    ] {
        let _held = lock::acquire(&path, purpose, Wait::No).unwrap().unwrap();
        let context = seeddesk_core::lock_diagnostics::read_lock_context_at(&path)
            .expect("the published record is readable")
            .expect("and is there");
        assert_eq!(context.purpose.as_str(), purpose.as_str());
        assert_eq!(context.pid, std::process::id());
    }
    assert_eq!(
        LockPurpose::ALL.len(),
        6,
        "a new purpose joins the list above"
    );
}

#[test]
fn the_keeper_clones_a_repository_as_soon_as_it_is_added() {
    let fixture = fixture();
    let (remote, url) = empty_remote(&fixture, "apps");
    commit(&remote, "trunk", "file", "x\n");
    fs::create_dir_all(fixture.locations.store()).unwrap();
    let changes = seeddesk_wait::Changes::of(fixture.locations.store()).unwrap();
    let stop = Arc::new(seeddesk_wait::Flag::new().unwrap());
    let keeper = start_keeper_at(fixture.locations.clone(), Arc::clone(&stop), None).unwrap();

    let name = add(&fixture, &url, None);
    let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(300));
    let ready = changes
        .wait_until(
            &|| seeddesk_test_seal::hang_guard::remaining(deadline),
            || state_of(&fixture, &name).is_some_and(|status| status.state == CloneState::Ready),
        )
        .unwrap();
    stop.raise();
    keeper.join().unwrap();
    assert!(ready, "the keeper cloned the repository once it was listed");
    assert!(fixture
        .locations
        .clone_directory(&name)
        .join("file")
        .exists());
}

const TOKEN: &str = "ghp_secret0123456789";

#[track_caller]
fn origin_of(path: &Path) -> String {
    git_in(path, &["config", "--get", "remote.origin.url"])
}

#[test]
fn a_retired_repositorys_sign_in_is_forgotten_unless_it_is_listed() {
    let fixture = fixture();
    let locations = &fixture.locations;
    let apps = add(
        &fixture,
        &format!("https://me:{TOKEN}@example.invalid/apps.git"),
        None,
    );
    let old = add(
        &fixture,
        &format!("https://keeper:{TOKEN}-old@example.invalid/old.git"),
        None,
    );
    configuration::remove(locations, &old).unwrap();
    credentials::forget_unlisted(locations, &apps).unwrap();
    credentials::forget_unlisted(locations, &old).unwrap();
    let kept = credentials::read(locations).unwrap();
    assert!(
        kept.repositories.contains_key(&apps),
        "a listed sign-in stays"
    );
    assert!(!kept.repositories.contains_key(&old));
}

#[test]
fn a_kept_sign_in_reaches_git_in_its_containment_only_through_seeddesks_helper() {
    let fixture = fixture();
    let locations = &fixture.locations;
    let name = add(
        &fixture,
        &format!("https://me:{TOKEN}@example.invalid/apps.git"),
        None,
    );
    let scripts = fixture._directory.path().join("scripts");
    fs::create_dir_all(&scripts).unwrap();
    let asked = scripts.join("persons-helper-was-asked");
    let persons_helper = scripts.join("persons-helper");
    seeddesk_test_seal::descriptors::write_executable(
        &persons_helper,
        format!(
            "#!/bin/sh\necho \"$1\" >> '{}'\necho username=person\necho password=persons-own\n", // atomic-write: exempt read only after the helper exited
            asked.display()
        )
        .as_bytes(),
    )
    .unwrap();
    let started = scripts.join("started");
    let request = scripts.join("request");
    // Stands in for this program started as the helper: it reads the
    // credential file it is pointed at, from inside the containment.
    let seeddesk_helper = scripts.join("seeddesk helper");
    seeddesk_test_seal::descriptors::write_executable(
        &seeddesk_helper,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\ncat > '{}'\n\
             if [ \"$3\" = get ] && grep -q '\"me\"' \"${}\"; then\n\
             echo username=me\necho password=from-seeddesk\nfi\n", // atomic-write: exempt read only after the helper exited
            started.display(),
            request.display(),
            credentials::CREDENTIALS_VARIABLE
        )
        .as_bytes(),
    )
    .unwrap();
    let global = scripts.join("gitconfig");
    seeddesk_atomic_file::write(
        &global,
        format!("[credential]\n\thelper = {}\n", persons_helper.display()),
    )
    .unwrap();

    let mut command = git_command(
        locations,
        GitSetup::Person,
        None,
        ["credential", "fill"].map(OsStr::new),
    );
    command
        .envs(remote::git_environment(
            locations,
            Some((&name, &seeddesk_helper)),
            None,
        ))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", &global)
        .current_dir(fixture._directory.path());
    let filled = crate::command_stdout_with_input(
        &mut command,
        "Asset Repositories credential test",
        b"protocol=https\nhost=example.invalid\n\n",
        LOCAL_GIT_TIMEOUT,
    )
    .unwrap();
    assert!(filled.contains("username=me\n"), "{filled}");
    assert!(filled.contains("password=from-seeddesk\n"), "{filled}");
    assert!(!asked.exists(), "the person's own helper was asked");
    assert_eq!(
        fs::read_to_string(&started).unwrap(),
        format!("{}\napps\nget\n", credentials::HELPER_ARGUMENT)
    );
    assert!(fs::read_to_string(&request)
        .unwrap()
        .contains("host=example.invalid\n"));
}

#[test]
fn a_listed_address_or_clone_origin_holding_a_sign_in_is_refused_and_nothing_reaches_the_remote() {
    let fixture = fixture();
    let locations = &fixture.locations;
    let (_remote, _url, _first, kept) = cloned_remote(&fixture, "kept", "x\n");
    assert_eq!(state_of(&fixture, &kept).unwrap().state, CloneState::Ready);

    let fresh = RepositoryName::parse("fresh").unwrap();
    let kept_url = format!("https://me:{TOKEN}@example.invalid/kept.git");
    clone_git(&fixture, &kept, &["remote", "set-url", "origin", &kept_url]);
    write_configuration(
        locations,
        &Configuration {
            repositories: vec![
                codev_entry(&kept, kept_url.clone()),
                codev_entry(
                    &fresh,
                    format!("https://me:{TOKEN}@example.invalid/fresh.git"),
                ),
            ],
        },
    );

    let pass = keep_clones(locations, None, START + 2 * interval_ms());
    assert_eq!(pass.next_look, FETCH_INTERVAL);
    assert!(
        !locations.clone_directory(&fresh).exists(),
        "nothing was cloned"
    );
    assert!(staging_is_empty(&fixture));
    assert_eq!(
        origin_of(&locations.clone_directory(&kept)),
        kept_url,
        "the clone stays as it was, its address untouched"
    );
    for (name, state) in [
        (&kept, CloneState::FetchFailed),
        (&fresh, CloneState::CloneFailed),
    ] {
        let known = state_of(&fixture, name).unwrap();
        assert_eq!(known.state, state, "{name}");
        assert!(
            known
                .message
                .as_deref()
                .unwrap()
                .contains("remove the repository and add it again"),
            "{known:?}"
        );
        assert!(!known.url.contains(TOKEN), "{}", known.url);
    }
    assert!(!fs::read_to_string(locations.status_file())
        .unwrap()
        .contains(TOKEN));
    assert_eq!(
        state_of(&fixture, &kept).unwrap().head,
        state_of(&fixture, &kept).unwrap().upstream,
        "what was known of the clone is kept"
    );

    let directory = locations.clone_directory(&kept);
    let listed = configuration::read(locations).unwrap();
    assert_eq!(
        refused(
            locations,
            &listed.repositories[0],
            &directory,
            START + 3 * interval_ms()
        ),
        Some(FETCH_INTERVAL),
        "it stays refused until the person adds it again"
    );
    assert_eq!(origin_of(&directory), kept_url);
}

#[test]
fn a_paused_repository_is_fetched_again_once_its_push_address_holds_no_userinfo() {
    let fixture = fixture();
    let locations = &fixture.locations;
    let (remote, _url, _first, name) = cloned_apps(&fixture, "x\n");
    assert_eq!(state_of(&fixture, &name).unwrap().state, CloneState::Ready);
    // Empty userinfo in the push address, which Git would use to push.
    clone_git(
        &fixture,
        &name,
        &[
            "config",
            "remote.origin.pushurl",
            "https://@example.invalid/apps.git",
        ],
    );
    let paused_at = START + 2 * interval_ms();
    assert_eq!(
        keep_clones(locations, None, paused_at).next_look,
        FETCH_INTERVAL
    );
    let paused = state_of(&fixture, &name).unwrap();
    assert_eq!(paused.state, CloneState::FetchFailed);
    assert_eq!(paused.message.as_deref(), Some(SIGNIN_IN_ADDRESS));

    clone_git(
        &fixture,
        &name,
        &[
            "config",
            "remote.origin.pushurl",
            "https://example.invalid/apps.git",
        ],
    );
    let newer = commit(&remote, "trunk", "file", "y\n");
    keep_clones(locations, None, paused_at + 2 * interval_ms());
    let fetched = state_of(&fixture, &name).unwrap();
    assert_eq!(fetched.state, CloneState::Ready, "{fetched:?}");
    assert_eq!(fetched.upstream.as_deref(), Some(newer.as_str()));
}

#[test]
fn an_origin_whose_sign_in_cannot_be_separated_is_left_alone_and_stays_refused() {
    let fixture = fixture();
    let locations = &fixture.locations;
    let (_remote, _url, _first, name) = cloned_apps(&fixture, "x\n");
    // A push address with space before its scheme: it holds a sign-in that
    // cannot be taken out of it, so no Git command may be given it.
    let spaced = format!(" https://me:{TOKEN}@example.invalid/apps.git");
    clone_git(
        &fixture,
        &name,
        &["config", "remote.origin.pushurl", &spaced],
    );
    let at = START + 2 * interval_ms();
    assert_eq!(keep_clones(locations, None, at).next_look, FETCH_INTERVAL);
    assert_eq!(
        clone_git(
            &fixture,
            &name,
            &["config", "--get", "remote.origin.pushurl"]
        ),
        spaced.trim(),
        "the value is left exactly as it was"
    );
    assert!(
        !credentials::read(locations)
            .unwrap()
            .repositories
            .contains_key(&name),
        "nothing was kept from it"
    );
    let paused = state_of(&fixture, &name).unwrap();
    assert_eq!(paused.state, CloneState::FetchFailed);
    assert_eq!(paused.message.as_deref(), Some(SIGNIN_IN_ADDRESS));
    assert!(!fs::read_to_string(locations.status_file())
        .unwrap()
        .contains(TOKEN));
    assert_eq!(
        keep_clones(locations, None, at + 1).next_look,
        FETCH_INTERVAL,
        "it stays refused"
    );
}

#[test]
fn locked_keyring_remote_failures_explain_how_to_unlock_without_hiding_redirects() {
    let locked = RemoteFailure {
        detail: "fatal: could not read Username for 'https://github.com'".to_owned(),
        exit: Some(128),
        redirect: None,
        keyring_locked: true,
    }
    .explained("fallback");
    assert!(
        locked.message.contains("login keyring is locked"),
        "{}",
        locked.message
    );
    assert!(locked.message.contains("Settings"), "{}", locked.message);

    let redirected = RemoteFailure {
        detail: "301".to_owned(),
        exit: Some(128),
        redirect: Some("https://example.invalid/moved.git".to_owned()),
        keyring_locked: true,
    }
    .explained("fallback");
    assert!(
        redirected
            .message
            .contains("https://example.invalid/moved.git"),
        "{}",
        redirected.message
    );

    let ordinary = RemoteFailure {
        detail: "network down".to_owned(),
        exit: None,
        redirect: None,
        keyring_locked: false,
    }
    .explained("fallback");
    assert_eq!(ordinary.kind(), "class=no_exit exit=none");
    assert_eq!(locked.kind(), "class=keyring_locked exit=128");
    assert_eq!(ordinary.message, "fallback");
}

#[test]
fn external_repository_fetch_detects_history_rewrite_holds_upstream_and_clears_on_recovery() {
    let fixture = fixture();
    let (remote, _url, c1, name) = cloned_apps(&fixture, "one\n");

    let c2 = commit(&remote, "trunk", "file", "two\n");
    let t1 = START + interval_ms();
    keep_clones(&fixture.locations, None, t1);
    let fetched = state_of(&fixture, &name).unwrap();
    assert_eq!(fetched.state, CloneState::Ready);
    assert_eq!(fetched.head.as_deref(), Some(c1.as_str()));
    assert_eq!(fetched.upstream.as_deref(), Some(c2.as_str()));
    assert_eq!(fetched.history_rewritten, None);

    let rewritten = rewrite_branch(&remote, "trunk", Some(&c1), "file", "rewritten\n");
    let t2 = t1 + interval_ms();
    keep_clones(&fixture.locations, None, t2);
    let locked = state_of(&fixture, &name).unwrap();
    assert_eq!(locked.state, CloneState::Ready);
    assert_eq!(
        locked.upstream.as_deref(),
        Some(c2.as_str()),
        "upstream stays pinned at the previously seen commit"
    );
    assert_eq!(
        clone_git(&fixture, &name, &["rev-parse", "refs/remotes/origin/trunk"]),
        c2,
        "refs/remotes/origin/trunk is not updated on a rewrite"
    );
    assert_eq!(locked.head.as_deref(), Some(c1.as_str()));
    assert_eq!(
        locked.history_rewritten,
        Some(HistoryRewritten {
            expected: c2.clone(),
            found: rewritten.clone(),
            at_unix_ms: t2,
        })
    );
    assert!(
        locked
            .message
            .as_deref()
            .is_some_and(|message| message.contains("rewritten")),
        "{locked:?}"
    );

    let t3 = t2 + interval_ms();
    keep_clones(&fixture.locations, None, t3);
    let retried = state_of(&fixture, &name).unwrap();
    assert_eq!(retried.upstream.as_deref(), Some(c2.as_str()));
    assert_eq!(
        retried.history_rewritten,
        Some(HistoryRewritten {
            expected: c2.clone(),
            found: rewritten.clone(),
            at_unix_ms: t2,
        })
    );

    let offline = fixture.remotes.join("apps-offline.git");
    fs::rename(&remote, &offline).unwrap();
    let t4 = t3 + interval_ms();
    keep_clones(&fixture.locations, None, t4);
    let failed = state_of(&fixture, &name).unwrap();
    assert_eq!(failed.state, CloneState::FetchFailed);
    assert_eq!(failed.upstream.as_deref(), Some(c2.as_str()));
    assert_eq!(
        failed.history_rewritten,
        Some(HistoryRewritten {
            expected: c2.clone(),
            found: rewritten,
            at_unix_ms: t2,
        })
    );

    fs::rename(&offline, &remote).unwrap();
    let c3 = rewrite_branch(&remote, "trunk", Some(&c2), "file", "three\n");
    let t5 = t4 + interval_ms();
    keep_clones(&fixture.locations, None, t5);
    let recovered = state_of(&fixture, &name).unwrap();
    assert_eq!(recovered.state, CloneState::Ready);
    assert_eq!(recovered.history_rewritten, None);
    assert_eq!(recovered.message, None);
    assert_eq!(recovered.upstream.as_deref(), Some(c3.as_str()));
    assert_eq!(recovered.head.as_deref(), Some(c1.as_str()));
    assert_eq!(
        clone_git(&fixture, &name, &["rev-parse", "refs/remotes/origin/trunk"]),
        c3
    );
}

#[test]
fn external_repository_advances_head_only_on_explicit_fast_forward_approval() {
    let fixture = fixture();
    let (remote, _url, c1, name) = cloned_apps(&fixture, "one\n");

    let c2 = commit(&remote, "trunk", "file", "two\n");
    let t1 = START + interval_ms();
    keep_clones(&fixture.locations, None, t1);
    let clone = fixture.locations.clone_directory(&name);
    assert_eq!(
        state_of(&fixture, &name).unwrap().head.as_deref(),
        Some(c1.as_str())
    );
    assert_eq!(
        state_of(&fixture, &name).unwrap().upstream.as_deref(),
        Some(c2.as_str())
    );
    assert_eq!(fs::read_to_string(clone.join("file")).unwrap(), "one\n");

    let dirty = clone.join("local.txt");
    seeddesk_atomic_file::write(&dirty, "uncommitted\n").unwrap();
    approve_from_clone(&fixture.locations, &name, &c2, t1);
    keep_clones(&fixture.locations, None, t1 + 1);
    assert_eq!(
        state_of(&fixture, &name).unwrap().head.as_deref(),
        Some(c1.as_str()),
        "a dirty clone is not advanced"
    );

    fs::remove_file(&dirty).unwrap();
    keep_clones(&fixture.locations, None, t1 + 2);
    let advanced = state_of(&fixture, &name).unwrap();
    assert_eq!(advanced.head.as_deref(), Some(c2.as_str()));
    assert_eq!(advanced.upstream.as_deref(), Some(c2.as_str()));
    assert_eq!(fs::read_to_string(clone.join("file")).unwrap(), "two\n");

    let c3 = commit(&remote, "trunk", "file", "three\n");
    let t2 = t1 + interval_ms();
    keep_clones(&fixture.locations, None, t2);
    let behind = state_of(&fixture, &name).unwrap();
    assert_eq!(behind.upstream.as_deref(), Some(c3.as_str()));
    assert_eq!(behind.head.as_deref(), Some(c2.as_str()));
    assert_eq!(fs::read_to_string(clone.join("file")).unwrap(), "two\n");

    approve_from_clone(&fixture.locations, &name, &c1, t2);
    keep_clones(&fixture.locations, None, t2 + 1);
    assert_eq!(
        state_of(&fixture, &name).unwrap().head.as_deref(),
        Some(c2.as_str())
    );

    approve_from_clone(&fixture.locations, &name, &c3, t2 + 1);
    keep_clones(&fixture.locations, None, t2 + 2);
    assert_eq!(
        state_of(&fixture, &name).unwrap().head.as_deref(),
        Some(c3.as_str())
    );
    assert_eq!(fs::read_to_string(clone.join("file")).unwrap(), "three\n");

    let (empty, empty_url) = empty_remote(&fixture, "fresh-external");
    let fresh = add(&fixture, &empty_url, None);
    keep_clones(&fixture.locations, None, t2 + 3);
    assert_eq!(state_of(&fixture, &fresh).unwrap().head, None);
    let first = commit(&empty, "trunk", "hello", "world\n");
    let t3 = t2 + 3 + interval_ms();
    keep_clones(&fixture.locations, None, t3);
    let unborn = state_of(&fixture, &fresh).unwrap();
    assert_eq!(unborn.head, None);
    assert_eq!(unborn.upstream.as_deref(), Some(first.as_str()));
    approve_from_clone(&fixture.locations, &fresh, &first, t3);
    keep_clones(&fixture.locations, None, t3 + 1);
    let checked_out = state_of(&fixture, &fresh).unwrap();
    assert_eq!(checked_out.head.as_deref(), Some(first.as_str()));
    assert_eq!(
        fs::read_to_string(fixture.locations.clone_directory(&fresh).join("hello")).unwrap(),
        "world\n"
    );
}

#[test]
fn co_dev_repository_preserves_fetch_behavior_and_clears_history_rewritten() {
    let fixture = fixture();
    let (remote, _url, c1, name) = cloned_remote(&fixture, "co-dev-apps", "one\n");

    let rewritten = rewrite_branch(&remote, "trunk", None, "file", "rewritten\n");
    let t1 = START + interval_ms();
    keep_clones(&fixture.locations, None, t1);
    assert_eq!(
        state_of(&fixture, &name).unwrap().history_rewritten,
        Some(HistoryRewritten {
            expected: c1,
            found: rewritten.clone(),
            at_unix_ms: t1,
        })
    );

    assert!(
        configuration::set_trust(&fixture.locations, &name, RepositoryTrust::CoDev, None).unwrap()
    );
    keep_clones(&fixture.locations, None, t1 + 1);
    assert_eq!(state_of(&fixture, &name).unwrap().history_rewritten, None);

    let t2 = t1 + interval_ms();
    keep_clones(&fixture.locations, None, t2);
    let fetched = state_of(&fixture, &name).unwrap();
    assert_eq!(fetched.state, CloneState::Ready);
    assert_eq!(fetched.history_rewritten, None);
    assert_eq!(fetched.upstream.as_deref(), Some(rewritten.as_str()));
    assert_eq!(
        clone_git(&fixture, &name, &["rev-parse", "refs/remotes/origin/trunk"]),
        rewritten
    );
}

#[test]
fn external_repository_populates_candidate_profile_statically_and_clears_on_rewrite_or_co_dev() {
    use seeddesk_asset_repositories::{CapabilityFact, RiskLevel};

    let fixture = fixture();
    let canary = fixture._directory.path().join("foreign-code-ran");
    let (remote, url) = empty_remote(&fixture, "ext-profile");
    let manifest_c1 = app_manifest(
        "timer",
        "Focus Timer",
        "background = true\n\
         [capabilities]\n\
         network = { domains = [\"api.example.invalid\"] }\n\
         midi = true\n",
    );
    let hostile_makefile = format!("all:\n\ttouch '{}'\n\texit 1\n", canary.display());
    let hostile_build_rs = format!(
        "fn main() {{ std::fs::write({:?}, \"ran\").unwrap(); }}\n",
        canary.display().to_string()
    );
    let c1 = commit_trunk(
        &remote,
        &[
            ("timer/seeddesk-app.toml", &manifest_c1),
            ("timer/build.rs", &hostile_build_rs),
            ("Makefile", &hostile_makefile),
            ("paper/seeddesk-asset.toml", THEME_MANIFEST),
            ("paper/theme.json", "{}\n"),
        ],
    );
    let name = add(&fixture, &url, None);

    keep_clones(&fixture.locations, None, START);
    assert!(
        !canary.exists(),
        "static inspection must never execute foreign code"
    );
    let initial = state_of(&fixture, &name).unwrap();
    let candidate = initial
        .candidate_profile
        .as_ref()
        .expect("external repository populates candidate_profile on clone");
    assert_eq!(candidate.commit, c1);
    assert_eq!(candidate.profile.highest_risk, RiskLevel::NetworkAccess);
    assert_eq!(candidate.profile.themes, vec!["paper".to_owned()]);
    let timer = &candidate.profile.apps["timer"];
    assert_eq!(timer.risk_level, RiskLevel::NetworkAccess);
    assert!(timer.background);
    assert!(timer.facts.contains(&CapabilityFact::NetworkDomains(vec![
        "api.example.invalid".to_owned()
    ])));
    assert!(timer.facts.contains(&CapabilityFact::Background));
    assert!(timer.facts.contains(&CapabilityFact::Midi));

    let manifest_c2 = app_manifest(
        "timer",
        "Focus Timer",
        "[capabilities]\nhost_access = true\n",
    );
    let c2 = commit_trunk(&remote, &[("timer/seeddesk-app.toml", &manifest_c2)]);
    let t1 = START + interval_ms();
    keep_clones(&fixture.locations, None, t1);
    assert!(!canary.exists());
    let updated = state_of(&fixture, &name).unwrap();
    assert_eq!(updated.head.as_deref(), Some(c1.as_str()));
    assert_eq!(updated.upstream.as_deref(), Some(c2.as_str()));
    let candidate_c2 = updated.candidate_profile.as_ref().unwrap();
    assert_eq!(candidate_c2.commit, c2);
    assert_eq!(candidate_c2.profile.highest_risk, RiskLevel::UnconfinedHost);
    assert!(candidate_c2.profile.apps["timer"]
        .facts
        .contains(&CapabilityFact::HostAccess));
    assert!(candidate_c2.profile.themes.is_empty());

    let offline = fixture.remotes.join("ext-profile-offline.git");
    fs::rename(&remote, &offline).unwrap();
    let t2 = t1 + interval_ms();
    keep_clones(&fixture.locations, None, t2);
    let fetch_failed = state_of(&fixture, &name).unwrap();
    assert_eq!(fetch_failed.state, CloneState::FetchFailed);
    assert_eq!(
        fetch_failed
            .candidate_profile
            .as_ref()
            .map(|c| c.commit.as_str()),
        Some(c2.as_str())
    );
    fs::rename(&offline, &remote).unwrap();

    commit_tree_with_parent(
        &remote,
        "trunk",
        Some(Some(&c1)),
        &[("timer/seeddesk-app.toml", &manifest_c1)],
    );
    let t3 = t2 + interval_ms();
    keep_clones(&fixture.locations, None, t3);
    let rewritten = state_of(&fixture, &name).unwrap();
    assert!(rewritten.history_rewritten.is_some());
    assert_eq!(rewritten.candidate_profile, None);

    let c3 = commit_tree_with_parent(
        &remote,
        "trunk",
        Some(Some(&c2)),
        &[("timer/seeddesk-app.toml", &manifest_c1)],
    );
    let t4 = t3 + interval_ms();
    keep_clones(&fixture.locations, None, t4);
    let recovered = state_of(&fixture, &name).unwrap();
    assert_eq!(recovered.history_rewritten, None);
    assert_eq!(
        recovered
            .candidate_profile
            .as_ref()
            .map(|c| c.commit.as_str()),
        Some(c3.as_str())
    );

    assert!(
        configuration::set_trust(&fixture.locations, &name, RepositoryTrust::CoDev, None).unwrap()
    );
    keep_clones(&fixture.locations, None, t4 + 1);
    assert_eq!(state_of(&fixture, &name).unwrap().candidate_profile, None);

    assert!(
        configuration::set_trust(&fixture.locations, &name, RepositoryTrust::External, None)
            .unwrap()
    );
    keep_clones(&fixture.locations, None, t4 + 2);
    assert_eq!(
        state_of(&fixture, &name)
            .unwrap()
            .candidate_profile
            .as_ref()
            .map(|c| c.commit.as_str()),
        Some(c3.as_str())
    );
}

#[test]
fn external_repository_ratchet_refuses_missing_approval_new_packages_and_every_escalation() {
    let fixture = fixture();
    let (remote, url) = empty_remote(&fixture, "ratchet-repo");
    let base_alpha = app_manifest("alpha", "Alpha", "");
    let c1 = commit_trunk(
        &remote,
        &[
            ("alpha/seeddesk-app.toml", &base_alpha),
            ("paper/seeddesk-asset.toml", THEME_MANIFEST),
            ("paper/theme.json", "{}\n"),
        ],
    );
    let name = add(&fixture, &url, None);
    keep_clones(&fixture.locations, None, START);

    let assert_refused = |expected_head: &str, expected_token: &str, context: &str| {
        let status = state_of(&fixture, &name).unwrap();
        assert_eq!(status.head.as_deref(), Some(expected_head), "{context}");
        let report = status
            .reports
            .get(RATCHET_REPORT)
            .unwrap_or_else(|| panic!("expected failed ratchet report for {context}"));
        assert!(report.failed, "{context}");
        assert!(
            report.message.contains(expected_token),
            "{context}: {}",
            report.message
        );
    };

    let c2 = commit_trunk(
        &remote,
        &[
            ("alpha/seeddesk-app.toml", &base_alpha),
            ("paper/seeddesk-asset.toml", THEME_MANIFEST),
            ("paper/theme.json", "{}\n"),
            ("README.md", "v2\n"),
        ],
    );
    let mut now = START + interval_ms();
    keep_clones(&fixture.locations, None, now);
    assert!(configuration::approve_commit(&fixture.locations, &name, &c2).unwrap());
    now += 1;
    keep_clones(&fixture.locations, None, now);
    assert_refused(
        &c1,
        "No capability approval",
        "HEAD must not advance when no capability approval exists",
    );

    approve_from_clone(&fixture.locations, &name, &c2, now);
    now += 1;
    keep_clones(&fixture.locations, None, now);
    let approved_c2 = state_of(&fixture, &name).unwrap();
    assert_eq!(approved_c2.head.as_deref(), Some(c2.as_str()));
    assert!(
        !approved_c2.reports.contains_key(RATCHET_REPORT),
        "ratchet report must clear after valid approval"
    );

    struct EscalationCase {
        label: &'static str,
        files: Vec<(&'static str, String)>,
        expected_token: &'static str,
    }
    let case = |label: &'static str,
                files: Vec<(&'static str, String)>,
                expected_token: &'static str| EscalationCase {
        label,
        files,
        expected_token,
    };
    let alpha_cap = |label: &'static str, extra: &str| {
        case(
            label,
            vec![(
                "alpha/seeddesk-app.toml",
                app_manifest("alpha", "Alpha", extra),
            )],
            "alpha",
        )
    };
    let beta_manifest = app_manifest("beta", "Beta", "");
    let escalation_cases = vec![
        case(
            "new app",
            vec![
                ("alpha/seeddesk-app.toml", base_alpha.clone()),
                ("beta/seeddesk-app.toml", beta_manifest),
                ("paper/seeddesk-asset.toml", THEME_MANIFEST.to_owned()),
                ("paper/theme.json", "{}\n".to_owned()),
            ],
            "beta",
        ),
        case(
            "new theme",
            vec![
                ("alpha/seeddesk-app.toml", base_alpha.clone()),
                ("paper/seeddesk-asset.toml", THEME_MANIFEST.to_owned()),
                ("paper/theme.json", "{}\n".to_owned()),
                ("ink/seeddesk-asset.toml", THEME_MANIFEST.to_owned()),
                ("ink/theme.json", "{}\n".to_owned()),
            ],
            "ink",
        ),
        alpha_cap(
            "network domains",
            "[capabilities]\nnetwork = { domains = [\"api.example.invalid\"] }\n",
        ),
        alpha_cap(
            "network internet",
            "[capabilities]\nnetwork = \"internet\"\n",
        ),
        alpha_cap("background", "background = true\n"),
        alpha_cap("midi", "[capabilities]\nmidi = true\n"),
        alpha_cap(
            "hid",
            "[capabilities]\nhid = [{ vendor = 0x1234, product = 0x5678 }]\n",
        ),
        alpha_cap(
            "mutator_attention",
            "[capabilities]\nmutator_attention = true\n",
        ),
        alpha_cap("keyring", "[capabilities]\nkeyring = true\n"),
        alpha_cap("app_ipc", "[capabilities]\napp_ipc = [\"peer-channel\"]\n"),
        alpha_cap("host_access", "[capabilities]\nhost_access = true\n"),
        alpha_cap(
            "malformed app manifest",
            "[capabilities]\nunknown_future_cap = true\n",
        ),
    ];

    for EscalationCase {
        label,
        files,
        expected_token,
    } in escalation_cases
    {
        let refs: Vec<(&str, &str)> = files
            .iter()
            .map(|(path, content)| (*path, content.as_str()))
            .collect();
        let next = commit_trunk(&remote, &refs);
        now += interval_ms();
        keep_clones(&fixture.locations, None, now);
        assert!(configuration::approve_commit(&fixture.locations, &name, &next).unwrap());
        now += 1;
        keep_clones(&fixture.locations, None, now);
        assert_refused(
            &c2,
            expected_token,
            &format!("HEAD must stay pinned when commit escalates ({label})"),
        );
    }

    let wide_alpha = app_manifest(
        "alpha",
        "Alpha",
        "background = true\n\
         [capabilities]\n\
         network = \"internet\"\n\
         midi = true\n\
         keyring = true\n\
         app_ipc = [\"sync-a\", \"sync-b\"]\n",
    );
    let wide_extra = app_manifest("extra", "Extra", "");
    let c_wide = commit_trunk(
        &remote,
        &[
            ("alpha/seeddesk-app.toml", &wide_alpha),
            ("extra/seeddesk-app.toml", &wide_extra),
            ("paper/seeddesk-asset.toml", THEME_MANIFEST),
            ("paper/theme.json", "{}\n"),
        ],
    );
    now += interval_ms();
    keep_clones(&fixture.locations, None, now);
    approve_from_clone(&fixture.locations, &name, &c_wide, now);
    now += 1;
    keep_clones(&fixture.locations, None, now);
    let at_wide = state_of(&fixture, &name).unwrap();
    assert_eq!(at_wide.head.as_deref(), Some(c_wide.as_str()));
    assert!(!at_wide.reports.contains_key(RATCHET_REPORT));

    let narrow_alpha = app_manifest(
        "alpha",
        "Alpha",
        "[capabilities]\n\
         network = { domains = [\"api.example.invalid\"] }\n\
         app_ipc = [\"sync-a\"]\n",
    );
    let c_narrow = commit_trunk(&remote, &[("alpha/seeddesk-app.toml", &narrow_alpha)]);
    now += interval_ms();
    keep_clones(&fixture.locations, None, now);
    assert!(configuration::approve_commit(&fixture.locations, &name, &c_narrow).unwrap());
    now += 1;
    keep_clones(&fixture.locations, None, now);
    let at_narrow = state_of(&fixture, &name).unwrap();
    assert_eq!(
        at_narrow.head.as_deref(),
        Some(c_narrow.as_str()),
        "narrowed capabilities and removed packages must be allowed"
    );
    assert!(!at_narrow.reports.contains_key(RATCHET_REPORT));
}

/// The keeper forgets the holds of processes that are gone a bounded pass at
/// a time, every clone's, until each round has reached the end of them, and
/// keeps the rest.
#[test]
fn the_keeper_forgets_the_holds_of_processes_that_are_gone_over_bounded_passes() {
    let fixture = fixture();
    let names = ["apps", "more-apps"].map(|name| RepositoryName::parse(name).unwrap());
    let backlog = holds::PRUNE_RECORDS_PER_PASS * 3 + 7;
    for name in &names {
        fs::create_dir_all(fixture.locations.clone_directory(name)).unwrap();
        holds::hold(
            &fixture.locations,
            name,
            HoldKind::Gate,
            "live",
            Binding::ThisProcess,
            START,
        )
        .unwrap();
        holds::hold(
            &fixture.locations,
            name,
            HoldKind::ChatWorktree,
            "chat-1",
            Binding::Durable,
            START,
        )
        .unwrap();
        let mut gone = holds::read_hold(&fixture.locations, name, HoldKind::Gate, "live")
            .unwrap()
            .unwrap()
            .record
            .unwrap();
        let process = gone.process.as_mut().unwrap();
        process.start_ticks += 1;
        let directory = fixture.locations.holds_directory(name);
        for index in 0..backlog {
            gone.holder = format!("canonical-check-{index}");
            seeddesk_atomic_file::write(
                directory.join(format!("gate.{}.json", gone.holder)),
                serde_json::to_vec(&gone).unwrap(),
            )
            .unwrap();
        }
    }
    let mut pruning = HoldsPruning::start(&fixture.locations);
    let mut passes = 1;
    while pruning.unfinished() {
        for name in &names {
            assert!(holds::holds(&fixture.locations, name).unwrap().len() >= 2);
        }
        pruning.pass(&fixture.locations);
        passes += 1;
        assert!(passes <= backlog.div_ceil(holds::PRUNE_RECORDS_PER_PASS) + 1);
    }
    assert!(passes > 1, "one pass read more than its bound");
    for name in &names {
        let mut left = holds::holds(&fixture.locations, name)
            .unwrap()
            .into_iter()
            .map(|hold| hold.record.unwrap().holder)
            .collect::<Vec<_>>();
        left.sort();
        assert_eq!(left, ["chat-1", "live"]);
    }
}

#[test]
fn hermetic_git_uses_none_of_the_persons_setup_and_downloads_no_large_files() {
    let fixture = fixture();
    let command = git_command(
        &fixture.locations,
        GitSetup::Hermetic,
        None,
        ["status"].map(OsStr::new),
    );
    let environment = command
        .get_envs()
        .map(|(key, value)| (key.to_owned(), value.map(OsStr::to_owned)))
        .collect::<Vec<_>>();
    for (key, value) in [
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ("GIT_ATTR_NOSYSTEM", "1"),
        ("GIT_LFS_SKIP_SMUDGE", "1"),
    ] {
        assert!(
            environment.contains(&(key.into(), Some(value.into()))),
            "{key} in {environment:?}"
        );
    }
    for inherited in [
        "GIT_CONFIG_COUNT",
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG_SYSTEM",
    ] {
        assert!(
            environment.contains(&(inherited.into(), None)),
            "{inherited} is removed"
        );
    }
    let arguments = command
        .get_args()
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    for setting in ["core.hooksPath=/dev/null", "core.fsmonitor=false"] {
        assert!(
            arguments.windows(2).any(|pair| pair == ["-c", setting]),
            "{setting} in {arguments:?}"
        );
    }
    assert_eq!(arguments.last().map(String::as_str), Some("status"));
    assert!(
        !arguments
            .iter()
            .any(|argument| argument.contains("filter.lfs")),
        "no Git LFS filter is named: {arguments:?}"
    );

    let person = git_command(&fixture.locations, GitSetup::Person, None, []);
    assert!(person
        .get_envs()
        .all(|(key, _)| key != "GIT_CONFIG_GLOBAL" && key != "GIT_LFS_SKIP_SMUDGE"));
    assert_eq!(GitSetup::of(RepositoryTrust::External), GitSetup::Hermetic);
    assert_eq!(GitSetup::of(RepositoryTrust::CoDev), GitSetup::Person);
}

#[test]
fn an_external_clone_starts_from_none_of_the_persons_templates() {
    let fixture = fixture();
    let (_remote, _url, _first, name) = cloned_apps(&fixture, "one\n");
    let clone = fixture.locations.clone_directory(&name);
    assert_eq!(fs::read_to_string(clone.join("file")).unwrap(), "one\n");
    // Git's templates are where hooks come from; an external clone has none.
    assert!(
        !clone.join(".git/hooks").exists(),
        "an external clone holds no hooks folder"
    );
}

#[test]
fn an_approved_external_commit_keeping_no_large_files_is_ready_to_build_at_once() {
    let fixture = fixture();
    let (_remote, _url, c1, name) = cloned_apps(&fixture, "one\n");
    let clone = fixture.locations.clone_directory(&name);
    assert!(
        !lfs::downloaded(&clone, &c1),
        "nothing is settled for a commit nobody approved"
    );
    approve_from_clone(&fixture.locations, &name, &c1, START);
    keep_clones(&fixture.locations, None, START + 1);
    assert!(lfs::downloaded(&clone, &c1));
    assert!(!state_of(&fixture, &name)
        .unwrap()
        .reports
        .contains_key(lfs::LFS_REPORT));
}

#[test]
fn an_approved_commit_keeping_large_files_says_when_git_lfs_is_missing() {
    let fixture = fixture();
    let (remote, url) = empty_remote(&fixture, "apps");
    let c1 = commit_trunk(
        &remote,
        &[
            (
                "sub/.gitattributes",
                "*.bin filter=lfs diff=lfs merge=lfs -text\n",
            ),
            ("file", "one\n"),
            (
                "sub/large.bin",
                "version https://git-lfs.github.com/spec/v1\noid sha256:4d7a214614ab2935c943f9e0ff69d22eadbb8f32b1258daaa5e2ca24d17e2393\nsize 12345\n",
            ),
        ],
    );
    let name = add(&fixture, &url, None);
    keep_clones(&fixture.locations, None, START);
    let clone = fixture.locations.clone_directory(&name);
    assert_eq!(
        lfs::commit_uses_lfs(&fixture.locations, &clone, &c1),
        Ok(true),
        "an LFS filter named in any folder's attributes counts"
    );
    approve_from_clone(&fixture.locations, &name, &c1, START);
    let entry = configuration::read(&fixture.locations)
        .unwrap()
        .repository(&name)
        .cloned()
        .unwrap();
    lfs::settle_without_git_lfs(&fixture.locations, &entry, &clone, &c1, START + 1);
    assert!(!lfs::downloaded(&clone, &c1), "the builder keeps waiting");
    let report = state_of(&fixture, &name).unwrap().reports[lfs::LFS_REPORT].clone();
    assert!(report.failed);
    assert!(
        report.message.contains("git-lfs is not installed"),
        "{}",
        report.message
    );

    lfs::mark_downloaded(&clone, &c1);
    lfs::settle_without_git_lfs(&fixture.locations, &entry, &clone, &c1, START + 2);
    assert!(!state_of(&fixture, &name)
        .unwrap()
        .reports
        .contains_key(lfs::LFS_REPORT));

    let plain = commit(&remote, "trunk", "file", "two\n");
    keep_clones(&fixture.locations, None, START + interval_ms());
    assert_eq!(
        lfs::commit_uses_lfs(&fixture.locations, &clone, &plain),
        Ok(false)
    );
}

/// Attributes that each change a file's bytes at checkout, with files they
/// apply to; Git's own UCS-2LE and the other conversions need no external
/// converter, so every supported host checks out the same bytes.
fn converting_files(round: &str) -> Vec<(&'static str, String)> {
    vec![
        (
            ".gitattributes",
            "[attr]wide working-tree-encoding=UCS-2LE\n\
             clock/seeddesk-app.toml wide\n\
             clock/src/main.rs ident\n\
             clock/run.bat text eol=crlf\n"
                .to_owned(),
        ),
        (
            "clock/seeddesk-app.toml",
            app_manifest("clock", &format!("Clock {round}"), ""),
        ),
        (
            "clock/src/main.rs",
            format!("// $Id$\nfn main() {{ println!(\"{round}\"); }}\n"),
        ),
        ("clock/run.bat", format!("@echo off\necho {round}\n")),
        ("sub/.gitattributes", "* ident\n".to_owned()),
        ("sub/notes.txt", format!("$Id$ {round}\n")),
    ]
}

fn commit_converting_files(remote: &Path, round: &str) -> String {
    let files = converting_files(round);
    let files = files
        .iter()
        .map(|(path, content)| (*path, content.as_str()))
        .collect::<Vec<_>>();
    commit_trunk(remote, &files)
}

fn assert_committed_bytes(fixture: &Fixture, name: &RepositoryName, commit: &str) {
    let clone = fixture.locations.clone_directory(name);
    assert_eq!(
        builder::clone_state(&fixture.locations, GitSetup::Hermetic, &clone),
        Ok(Some((commit.to_owned(), true)))
    );
    for (path, _) in converting_files("") {
        let blob = Command::new("git")
            .arg("-C")
            .arg(&clone)
            .args(["cat-file", "blob", &format!("HEAD:{path}")])
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .unwrap();
        assert!(blob.status.success(), "{path}");
        assert_eq!(
            fs::read(clone.join(path)).unwrap(),
            blob.stdout,
            "{path} holds its committed bytes"
        );
    }
}

#[test]
fn an_external_clone_is_checked_out_as_exactly_its_committed_bytes() {
    let fixture = fixture();
    let (remote, url) = empty_remote(&fixture, "apps");
    let c1 = commit_converting_files(&remote, "one");
    let name = add(&fixture, &url, None);
    keep_clones(&fixture.locations, None, START);
    assert_committed_bytes(&fixture, &name, &c1);

    let c2 = commit_converting_files(&remote, "two");
    let t1 = START + interval_ms();
    keep_clones(&fixture.locations, None, t1);
    approve_from_clone(&fixture.locations, &name, &c2, t1);
    keep_clones(&fixture.locations, None, t1 + 1);
    assert_eq!(
        state_of(&fixture, &name).unwrap().head.as_deref(),
        Some(c2.as_str())
    );
    assert_committed_bytes(&fixture, &name, &c2);
}

#[test]
fn an_external_clone_an_earlier_checkout_converted_is_written_again_from_its_commit() {
    let fixture = fixture();
    let (remote, url) = empty_remote(&fixture, "apps");
    let c1 = commit_converting_files(&remote, "one");
    let name = add(&fixture, &url, None);
    keep_clones(&fixture.locations, None, START);
    let clone = fixture.locations.clone_directory(&name);
    let marker = clone.join(".git").join(CHECKOUT_ATTRIBUTES_MARKER);
    assert!(marker.exists());

    // What a SeedDesk that kept no attributes of its own left: files the
    // repository's attributes converted, which Git takes as unchanged.
    fs::remove_file(clone.join(".git/info/attributes")).unwrap();
    fs::remove_file(&marker).unwrap();
    git_in(&clone, &["read-tree", "HEAD"]);
    git_in(&clone, &["checkout-index", "-a", "-f"]);
    assert_ne!(
        fs::read(clone.join("clock/run.bat")).unwrap(),
        b"@echo off\necho one\n",
        "the repository's attributes converted the file"
    );
    for (path, _) in converting_files("") {
        let file = fs::File::options()
            .write(true)
            .open(clone.join(path))
            .unwrap();
        let modified = file.metadata().unwrap().modified().unwrap();
        file.set_modified(modified - Duration::from_secs(60 * 60))
            .unwrap();
    }
    git_in(&clone, &["update-index", "-q", "--refresh"]);

    committed_assets::Committed::open(&fixture.locations, &clone, &c1).unwrap();
    assert!(!marker.exists());
    assert!(!clone.join(".git/info/attributes").exists());
    assert_committed_bytes(&fixture, &name, &c1);
    assert_eq!(
        fs::read_to_string(&marker).unwrap(),
        CHECKOUT_ATTRIBUTES,
        "the clone is recorded as written with the attributes in force"
    );
}

#[test]
fn an_external_clone_whose_git_info_is_a_link_runs_no_git_and_writes_nothing_through_it() {
    let fixture = fixture();
    let (_remote, _url, first, name) = cloned_apps(&fixture, "one\n");
    let clone = fixture.locations.clone_directory(&name);
    let outside = fixture._directory.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::remove_dir_all(clone.join(".git/info")).unwrap();
    fs::remove_file(clone.join(".git").join(CHECKOUT_ATTRIBUTES_MARKER)).unwrap();
    std::os::unix::fs::symlink(&outside, clone.join(".git/info")).unwrap();

    assert!(committed_assets::Committed::open(&fixture.locations, &clone, &first).is_err());
    assert!(builder::clone_state(&fixture.locations, GitSetup::Hermetic, &clone).is_err());
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
    assert!(!clone.join(".git").join(CHECKOUT_ATTRIBUTES_MARKER).exists());
}

#[test]
fn a_co_developed_clone_drops_the_attributes_its_external_past_left() {
    let fixture = fixture();
    let (_remote, _url, _first, name) = cloned_apps(&fixture, "one\n");
    let clone = fixture.locations.clone_directory(&name);
    let attributes = clone.join(".git/info/attributes");
    let marker = clone.join(".git").join(CHECKOUT_ATTRIBUTES_MARKER);
    assert_eq!(
        fs::read_to_string(&attributes).unwrap(),
        CHECKOUT_ATTRIBUTES
    );
    assert!(marker.exists());
    seeddesk_atomic_file::write(clone.join("file"), "changed\n").unwrap();

    assert!(
        configuration::set_trust(&fixture.locations, &name, RepositoryTrust::CoDev, None).unwrap()
    );
    let status = git(
        &fixture.locations,
        GitSetup::Person,
        Some(&clone),
        ["status", "--porcelain"].map(OsStr::new),
        LOCAL_GIT_TIMEOUT,
    )
    .unwrap();
    assert!(status.status.success());
    assert!(!attributes.exists());
    assert!(!marker.exists());
    assert_eq!(fs::read_to_string(clone.join("file")).unwrap(), "changed\n");

    seeddesk_atomic_file::write(&attributes, "*.txt text\n").unwrap();
    seeddesk_atomic_file::write(&marker, CHECKOUT_ATTRIBUTES).unwrap();
    git(
        &fixture.locations,
        GitSetup::Person,
        Some(&clone),
        ["status", "--porcelain"].map(OsStr::new),
        LOCAL_GIT_TIMEOUT,
    )
    .unwrap();
    assert_eq!(fs::read_to_string(&attributes).unwrap(), "*.txt text\n");
    assert!(!marker.exists());
}
