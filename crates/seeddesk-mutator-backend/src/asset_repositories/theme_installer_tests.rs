use super::super::tests::{
    approve_from_clone, logged, mark_clone_ready, outside_text, repo_report,
};
use super::*;
use crate::test_git::{commit_all, git_in as git_at, write_repo_file};
use seeddesk_asset_repositories::approvals;
use seeddesk_asset_repositories::{configuration, installation, RepositoryTrust};
use sha2::{Digest, Sha256};
use std::{
    cell::Cell,
    path::{Path, PathBuf},
};

const THEME_MANIFEST: &str = "schema=1\nkind='theme'\nfile='theme.json'\n";

struct Fixture {
    _home: tempfile::TempDir,
    locations: Locations,
    name: RepositoryName,
    clone: PathBuf,
}
#[track_caller]
fn fixture_with_trust(trust: RepositoryTrust) -> Fixture {
    let home = tempfile::tempdir().unwrap();
    let locations = Locations::under_home(home.path());
    let name = configuration::add_with_trust(
        &locations,
        "https://example.invalid/assets.git",
        None,
        trust,
    )
    .unwrap()
    .name;
    let clone = locations.clone_directory(&name);
    fs::create_dir_all(&clone).unwrap();
    git_at(&clone, &["init", "--quiet", "--initial-branch=main"]);
    Fixture {
        _home: home,
        locations,
        name,
        clone,
    }
}
const CO_DEV: WasmTrustContext = WasmTrustContext::CoDevRepository {
    approved_commit: true,
};
fn listed(trust: RepositoryTrust, approved_commit: Option<&str>) -> Listed<'_> {
    Listed {
        trust,
        approved_commit,
        record: None,
        readable: Readable::All,
    }
}
#[track_caller]
fn fixture() -> Fixture {
    fixture_with_trust(RepositoryTrust::CoDev)
}
#[track_caller]
fn put(f: &Fixture, path: &str, content: &str) {
    write_repo_file(&f.clone, path, content);
}
#[track_caller]
fn commit(f: &Fixture) -> String {
    commit_all(&f.clone, "change")
}
#[track_caller]
fn acquire_install_lock(f: &Fixture) -> lock::HeldLock {
    lock::acquire(
        &lock::installation_lock(&f.locations),
        LockPurpose::Installation,
        Wait::Yes,
    )
    .unwrap()
    .unwrap()
}
#[track_caller]
fn reconcile_with(
    f: &Fixture,
    commit: &str,
    validator: &str,
    previous: Option<&metadata::RepositoryThemes>,
    catalogue: &mut RepositoryThemes,
    validate: &impl Fn(&str, &str) -> Result<Theme, String>,
) -> metadata::RepositoryThemes {
    let source = Committed::open(&f.locations, &f.clone, commit).unwrap();
    reconcile(
        &source,
        &f.name,
        &|_| CO_DEV.into(),
        commit,
        validator,
        previous,
        catalogue,
        validate,
        f.locations.home(),
    )
    .unwrap()
    .attempt
}
#[track_caller]
fn reconcile_commit(
    f: &Fixture,
    commit: &str,
    validator: &str,
    previous: Option<&metadata::RepositoryThemes>,
    catalogue: &mut RepositoryThemes,
) -> metadata::RepositoryThemes {
    reconcile_with(
        f,
        commit,
        validator,
        previous,
        catalogue,
        &repository::validate_theme,
    )
}
#[track_caller]
fn ratchet_report(f: &Fixture) -> Option<seeddesk_asset_repositories::status::Report> {
    repo_report(&f.locations, &f.name, super::super::RATCHET_REPORT)
}
#[track_caller]
fn assert_ratchet_failed(f: &Fixture, expected_token: &str) {
    let report = ratchet_report(f).expect("failed ratchet report recorded");
    assert!(report.failed);
    assert!(
        report.message.contains(expected_token),
        "{}",
        report.message
    );
}
#[track_caller]
fn themes(f: &Fixture) -> Vec<RepositoryTheme> {
    read_catalogue(&f.locations).unwrap().themes
}
fn theme_ids(installed: &[RepositoryTheme]) -> Vec<&str> {
    installed.iter().map(|t| t.id.as_str()).collect()
}
#[track_caller]
fn repo_meta(f: &Fixture) -> metadata::RepositoryThemes {
    metadata::read(&f.locations).unwrap().repositories[&f.name].clone()
}
#[track_caller]
fn set_external(f: &Fixture, commit: Option<&str>) -> bool {
    configuration::set_trust(&f.locations, &f.name, RepositoryTrust::External, commit).unwrap()
}
#[track_caller]
fn reset_hard(f: &Fixture, commit: &str) {
    git_at(&f.clone, &["reset", "--quiet", "--hard", commit]);
}
#[track_caller]
fn approval_record(f: &Fixture) -> ApprovedRepository {
    approvals::read(&f.locations).unwrap().repositories[&f.name].clone()
}
#[track_caller]
fn edit_approval(f: &Fixture, edit: impl FnOnce(&mut ApprovedRepository)) {
    let mut record = approval_record(f);
    edit(&mut record);
    approvals::record(&f.locations, &f.name, record).unwrap();
}
#[track_caller]
fn has_theme_hold(f: &Fixture) -> bool {
    holds::holds(&f.locations, &f.name)
        .unwrap()
        .iter()
        .any(|hold| {
            hold.record
                .as_ref()
                .is_some_and(|hold| hold.holder == metadata::THEME_HOLDER)
        })
}
fn approval_files(f: &Fixture) -> [PathBuf; 3] {
    [
        f.locations.theme_modules(),
        f.locations.approvals(),
        f.locations.configuration().to_owned(),
    ]
}
fn changed_module() -> Vec<u8> {
    let mut changed = MODULE.to_vec();
    changed.extend(b"\0\x02\x01x");
    changed
}
fn padded_module(len: usize) -> Vec<u8> {
    let mut module = MODULE.to_vec();
    module.resize(len, 0);
    module
}
#[track_caller]
fn external_with_approved_moving_module() -> (Fixture, String) {
    let f = fixture_with_trust(RepositoryTrust::External);
    with_status(&f);
    package_with_module(&f, "moving", MODULE, built_from_source());
    let first = commit(&f);
    approve_commit_from_clone(&f, &first, 1);
    keep(&f.locations, 1);
    (f, first)
}
#[track_caller]
fn external_with_kept_paper_behind_unapproved_head() -> (Fixture, String) {
    let f = fixture_with_trust(RepositoryTrust::External);
    bundled_package(&f, "paper", "Kept");
    let approved = commit(&f);
    approve_commit_from_clone(&f, &approved, 1);
    keep(&f.locations, 1);
    put(&f, "later.txt", "a commit that is not approved");
    commit(&f);
    (f, approved)
}
fn base_theme(id: &str, label: &str) -> Theme {
    let mut theme = seeddesk_ui::appearance::theme::named("original").unwrap();
    theme.name = id.into();
    theme.label = label.into();
    theme
}
fn theme(id: &str, label: &str) -> String {
    serde_json::to_string(&base_theme(id, label)).unwrap()
}
fn package(f: &Fixture, id: &str, label: &str) {
    put(f, &format!("{id}/seeddesk-asset.toml"), THEME_MANIFEST);
    put(f, &format!("{id}/theme.json"), &theme(id, label));
}
fn empty() -> RepositoryThemes {
    RepositoryThemes {
        schema: 1,
        themes: vec![],
    }
}

#[test]
fn exact_commits_ignore_dirty_theme_and_manifest_changes() {
    let f = fixture();
    package(&f, "paper", "Committed");
    let commit = commit(&f);
    put(&f, ".git/info/attributes", "*.txt -text\n");
    put(&f, "paper/theme.json", "staged");
    git_at(&f.clone, &["add", "--", "paper/theme.json"]);
    put(&f, "paper/theme.json", "not a theme");
    put(&f, "paper/seeddesk-asset.toml", "invalid manifest");
    let mut catalogue = empty();
    let attempt = reconcile_commit(&f, &commit, "validator", None, &mut catalogue);
    assert!(attempt.problems.is_empty());
    assert_eq!(catalogue.themes[0].theme.label, "Committed");
    assert_eq!(catalogue.themes[0].commit, commit);
    assert_eq!(git_at(&f.clone, &["show", ":paper/theme.json"]), "staged");
    for (path, contents) in [
        ("paper/theme.json", "not a theme"),
        ("paper/seeddesk-asset.toml", "invalid manifest"),
        (".git/info/attributes", "*.txt -text\n"),
    ] {
        assert_eq!(
            fs::read_to_string(f.clone.join(path)).unwrap(),
            contents,
            "{path}"
        );
    }
    assert!(!f
        .clone
        .join(".git")
        .join(super::super::CHECKOUT_ATTRIBUTES_MARKER)
        .exists());
}

#[test]
fn invalid_updates_retain_last_good_while_independent_themes_install_and_deleted_manifests_remove()
{
    let f = fixture();
    package(&f, "paper", "First");
    let first = commit(&f);
    let mut catalogue = empty();
    let first_attempt = reconcile_commit(&f, &first, "v", None, &mut catalogue);
    let retained = catalogue.themes[0].clone();
    let mut invalid: Theme = serde_json::from_str(&theme("paper", "Bad update")).unwrap();
    invalid.spacing.widgets.shared_row_height = 0;
    put(
        &f,
        "paper/theme.json",
        &serde_json::to_string(&invalid).unwrap(),
    );
    package(&f, "warm", "Independent");
    let second = commit(&f);
    let attempt = reconcile_commit(&f, &second, "v", Some(&first_attempt), &mut catalogue);
    assert_eq!(catalogue.themes.len(), 2);
    assert_eq!(catalogue.themes[0], retained);
    assert_eq!(catalogue.themes[1].commit, second);
    assert_eq!(attempt.problems.len(), 1);
    assert!(attempt.problems[0].contains("spacing.widgets.shared_row_height"));
    put(
        &f,
        "paper/seeddesk-asset.toml",
        "schema=99\nkind='theme'\nfile='theme.json'",
    );
    let malformed = commit(&f);
    let attempt = reconcile_commit(&f, &malformed, "v", Some(&attempt), &mut catalogue);
    assert_eq!(
        catalogue.themes.len(),
        2,
        "malformed manifest retains its old theme"
    );
    fs::remove_file(f.clone.join("paper/seeddesk-asset.toml")).unwrap();
    let removed = commit(&f);
    reconcile_commit(&f, &removed, "v", Some(&attempt), &mut catalogue);
    assert_eq!(theme_ids(&catalogue.themes), ["warm"]);
}

#[test]
fn unchanged_source_inputs_reuse_success_and_failure_across_unrelated_commits() {
    let f = fixture();
    package(&f, "paper", "First");
    package(&f, "broken", "Bad");
    put(&f, "broken/theme.json", "invalid");
    let first = commit(&f);
    let count = Cell::new(0);
    let validate = |_: &str, s: &str| {
        count.set(count.get() + 1);
        Theme::parse(s)
    };
    let mut catalogue = empty();
    let old = reconcile_with(&f, &first, "v", None, &mut catalogue, &validate);
    assert_eq!(count.get(), 2);
    put(&f, "README.md", "unrelated");
    let second = commit(&f);
    reconcile_with(&f, &second, "v", Some(&old), &mut catalogue, &validate);
    assert_eq!(count.get(), 2);
    assert_eq!(catalogue.themes[0].commit, first);
    reconcile_with(
        &f,
        &second,
        "new-validator",
        Some(&old),
        &mut catalogue,
        &validate,
    );
    assert_eq!(count.get(), 4);
}

#[test]
fn removal_is_durable_does_not_touch_preview_or_application_holds_and_guardian_is_wired() {
    let f = fixture();
    package(&f, "paper", "Installed");
    commit(&f);
    // Use the ordinary keeper path, with the app layer unavailable: themes do
    // not depend on a running desktop accepting an executable installation.
    super::super::installer::tests::FakeLayer::new().with_installer(&f.locations, |installer| {
        super::super::keep_clones(&f.locations, Some(installer), 1);
    });
    assert_eq!(themes(&f).len(), 1);
    assert_eq!(metadata::read(&f.locations).unwrap().repositories.len(), 1);
    holds::hold(
        &f.locations,
        &f.name,
        HoldKind::Installation,
        installation::INSTALLATION_HOLDER,
        Binding::Durable,
        1,
    )
    .unwrap();
    let preview = repository::preview_path(f.locations.home());
    seeddesk_atomic_file::write(&preview, "independent preview").unwrap();
    configuration::remove(&f.locations, &f.name).unwrap();
    assert_eq!(keep(&f.locations, 2), FETCH_INTERVAL);
    assert!(themes(&f).is_empty());
    assert_eq!(fs::read_to_string(preview).unwrap(), "independent preview");
    let holds = holds::holds(&f.locations, &f.name).unwrap();
    assert_eq!(holds.len(), 1);
    assert_eq!(
        holds[0].record.as_ref().unwrap().holder,
        installation::INSTALLATION_HOLDER
    );
}

#[test]
fn a_damaged_attempt_cache_is_rebuilt_without_blocking_updates_or_removal() {
    let f = fixture();
    package(&f, "paper", "Installed");
    commit(&f);
    assert_eq!(keep(&f.locations, 1), FETCH_INTERVAL);

    seeddesk_atomic_file::write(metadata::record_path(&f.locations), "broken cache").unwrap();
    package(&f, "warm", "New theme");
    commit(&f);
    assert_eq!(keep(&f.locations, 2), FETCH_INTERVAL);
    assert_eq!(themes(&f).len(), 2);
    assert_eq!(repo_meta(&f).assets.len(), 2);

    seeddesk_atomic_file::write(metadata::record_path(&f.locations), "broken cache").unwrap();
    configuration::remove(&f.locations, &f.name).unwrap();
    assert_eq!(keep(&f.locations, 3), FETCH_INTERVAL);
    assert!(themes(&f).is_empty());
    assert!(metadata::read(&f.locations)
        .unwrap()
        .repositories
        .is_empty());
    assert!(!has_theme_hold(&f));
}

#[test]
fn malformed_catalogues_and_configuration_preserve_data_and_holds() {
    let f = fixture();
    package(&f, "paper", "Installed");
    commit(&f);
    keep(&f.locations, 1);
    let catalogue = fs::read(repository::catalogue_path(f.locations.home())).unwrap();
    let configuration = fs::read(f.locations.configuration()).unwrap();
    seeddesk_atomic_file::write(f.locations.configuration(), "broken configuration").unwrap();
    keep(&f.locations, 2);
    assert_eq!(
        fs::read(repository::catalogue_path(f.locations.home())).unwrap(),
        catalogue
    );
    seeddesk_atomic_file::write(f.locations.configuration(), configuration).unwrap();
    seeddesk_atomic_file::write(
        repository::catalogue_path(f.locations.home()),
        "broken catalogue",
    )
    .unwrap();
    assert_eq!(keep(&f.locations, 3), BUSY_RETRY);
    assert!(has_theme_hold(&f));
}

#[test]
fn committed_symlinks_and_oversized_themes_do_not_conceal_valid_independent_packages() {
    let f = fixture();
    package(&f, "paper", "Good");
    package(&f, "linked", "Link");
    package(&f, "large", "Large");
    fs::remove_file(f.clone.join("linked/theme.json")).unwrap();
    std::os::unix::fs::symlink("../paper/theme.json", f.clone.join("linked/theme.json")).unwrap();
    put(
        &f,
        "large/theme.json",
        &" ".repeat(assets::MAX_THEME_BYTES + 1),
    );
    put(&f, "unrelated/file:with-colon", "unrelated file");
    let commit = commit(&f);
    let mut catalogue = empty();
    let attempt = reconcile_commit(&f, &commit, "v", None, &mut catalogue);
    assert_eq!(theme_ids(&catalogue.themes), ["paper"]);
    assert_eq!(attempt.problems.len(), 2);
}

struct MemoryThemes {
    files: BTreeMap<PathBuf, Vec<u8>>,
    fail: Cell<bool>,
    fail_kind: bool,
    reads: Cell<usize>,
}
impl MemoryThemes {
    fn new(neighbour: bool, fail_kind: bool) -> Self {
        let mut files = BTreeMap::from([
            (
                PathBuf::from("broken/seeddesk-asset.toml"),
                b"schema=1\nkind='theme'\nfile='data/theme.json'\n".to_vec(),
            ),
            (
                PathBuf::from("broken/data/theme.json"),
                theme("broken", "Recovered").into_bytes(),
            ),
        ]);
        if neighbour {
            files.insert(
                PathBuf::from("good/seeddesk-asset.toml"),
                b"schema=1\nkind='theme'\nfile='theme.json'\n".to_vec(),
            );
            files.insert(
                PathBuf::from("good/theme.json"),
                theme("good", "Independent").into_bytes(),
            );
        }
        Self {
            files,
            fail: Cell::new(true),
            fail_kind,
            reads: Cell::new(0),
        }
    }
}
impl Source for MemoryThemes {
    fn directories(&self) -> Result<Vec<String>, String> {
        Ok(self
            .files
            .keys()
            .map(|path| {
                path.components()
                    .next()
                    .unwrap()
                    .as_os_str()
                    .to_str()
                    .unwrap()
                    .to_owned()
            })
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect())
    }
    fn kind(&self, path: &Path) -> Result<Option<assets::EntryKind>, String> {
        if self.fail.get() && self.fail_kind && path == Path::new("broken/data/theme.json") {
            return Err("injected operational path inspection failure".into());
        }
        Ok(if self.files.contains_key(path) {
            Some(assets::EntryKind::File)
        } else if self.files.keys().any(|file| file.starts_with(path)) {
            Some(assets::EntryKind::Directory)
        } else {
            None
        })
    }
    fn read(&self, path: &Path, limit: usize) -> Result<Vec<u8>, String> {
        self.reads.set(self.reads.get() + 1);
        if self.fail.get() && !self.fail_kind && path == Path::new("broken/seeddesk-asset.toml") {
            return Err("injected operational manifest read failure".into());
        }
        let bytes = self.files.get(path).ok_or("missing fixture file")?;
        assert!(bytes.len() <= limit);
        Ok(bytes.clone())
    }
}
impl ThemeSource for MemoryThemes {
    fn fingerprint(&self, package: &assets::Package) -> String {
        let mut hash = Sha256::new();
        hash.update(&self.files[&package.directory.join(assets::ASSET_MANIFEST)]);
        hash.update(&self.files[&package.directory.join(&package.file)]);
        seeddesk_core::digest::hex(hash.finalize())
    }
}

fn memory_pass(
    source: &MemoryThemes,
    name: &RepositoryName,
    catalogue: &mut RepositoryThemes,
    record: &mut metadata::Record,
) -> bool {
    let commit = "b".repeat(40);
    // These packages declare no bundle, so nothing is written below home.
    let home = tempfile::tempdir().unwrap();
    let old = record.repositories.get(name);
    if old.is_some_and(|old| {
        attempt_is_settled(old, &commit, "validator", catalogue, name, home.path())
    }) {
        return false;
    }
    let result = reconcile(
        source,
        name,
        &|_| CO_DEV.into(),
        &commit,
        "validator",
        old,
        catalogue,
        &repository::validate_theme,
        home.path(),
    )
    .unwrap();
    remember_attempt(record, name, result);
    true
}

#[test]
fn operational_discovery_retries_the_same_commit_after_restart_and_preserves_good_themes() {
    let name = RepositoryName::parse("test-assets").unwrap();
    for fail_kind in [false, true] {
        for neighbour in [false, true] {
            for installed in [false, true] {
                let source = MemoryThemes::new(neighbour, fail_kind);
                let mut catalogue = empty();
                let mut record = metadata::Record::default();
                if installed {
                    catalogue.themes.push(RepositoryTheme {
                        request: None,
                        repository: name.to_string(),
                        id: "broken".into(),
                        commit: "a".repeat(40),
                        theme: serde_json::from_str(&theme("broken", "Last working")).unwrap(),
                    });
                    record.repositories.insert(
                        name.clone(),
                        metadata::RepositoryThemes {
                            commit: "a".repeat(40),
                            validator: "validator".into(),
                            assets: BTreeMap::new(),
                            problems: vec![],
                            kept: BTreeMap::new(),
                        },
                    );
                }
                let retained = catalogue.themes.first().cloned();
                assert!(memory_pass(&source, &name, &mut catalogue, &mut record));
                assert!(
                    record.repositories.is_empty(),
                    "incomplete discovery cannot settle an empty or partial asset map"
                );
                assert_eq!(
                    catalogue.themes.len(),
                    usize::from(installed) + usize::from(neighbour)
                );
                if let Some(retained) = retained {
                    assert!(catalogue.themes.contains(&retained));
                }
                let after_removal = record.clone();
                assert!(memory_pass(&source, &name, &mut catalogue, &mut record));
                assert_eq!(
                    record, after_removal,
                    "repeated operational failure needs no additional metadata write"
                );
                // The actual schema-1 decoder is the restart boundary.
                record = metadata::parse(&serde_json::to_vec(&record).unwrap()).unwrap();
                source.fail.set(false);
                assert!(memory_pass(&source, &name, &mut catalogue, &mut record));
                let recovered = catalogue
                    .themes
                    .iter()
                    .find(|entry| entry.id == "broken")
                    .unwrap();
                assert_eq!(recovered.theme.label, "Recovered");
                assert_eq!(recovered.commit, "b".repeat(40));
                record = metadata::parse(&serde_json::to_vec(&record).unwrap()).unwrap();
                let reads = source.reads.get();
                assert!(!memory_pass(&source, &name, &mut catalogue, &mut record));
                assert_eq!(
                    source.reads.get(),
                    reads,
                    "complete inputs reuse the settled cache"
                );
            }
        }
    }
}

#[test]
fn permanent_discovery_refusals_settle_without_repeated_validation() {
    let name = RepositoryName::parse("test-assets").unwrap();
    for manifest in [
        b"not a manifest".as_slice(),
        b"schema=99\nkind='theme'\nfile='theme.json'".as_slice(),
        b"schema=1\nkind='theme'\nfile='missing/theme.json'".as_slice(),
        &[0xff][..],
    ] {
        let mut source = MemoryThemes::new(false, false);
        source.fail.set(false);
        source.files.insert(
            PathBuf::from("broken/seeddesk-asset.toml"),
            manifest.to_vec(),
        );
        let mut catalogue = empty();
        let mut record = metadata::Record::default();
        assert!(memory_pass(&source, &name, &mut catalogue, &mut record));
        assert!(!record.repositories[&name].problems.is_empty());
        assert!(catalogue.themes.is_empty());
        record = metadata::parse(&serde_json::to_vec(&record).unwrap()).unwrap();
        let reads = source.reads.get();
        assert!(!memory_pass(&source, &name, &mut catalogue, &mut record));
        assert_eq!(source.reads.get(), reads);
    }
}

#[track_caller]
fn approve_commit_from_clone(f: &Fixture, commit: &str, now: u64) {
    approve_from_clone(&f.locations, &f.name, commit, now);
}

#[test]
fn external_repository_installs_themes_only_for_exact_approved_commit_and_keeps_earlier_themes() {
    let f = fixture_with_trust(RepositoryTrust::External);
    package(&f, "paper", "One");
    let c1 = commit(&f);

    keep(&f.locations, 1);
    assert!(themes(&f).is_empty());
    assert!(
        !metadata::read(&f.locations)
            .unwrap()
            .repositories
            .contains_key(&f.name),
        "theme discovery must not run on an unapproved external commit"
    );
    assert!(
        holds::holds(&f.locations, &f.name).unwrap().is_empty(),
        "no installation hold is kept when nothing is installed"
    );

    approve_commit_from_clone(&f, &c1, 2);
    keep(&f.locations, 2);
    let installed = themes(&f);
    assert_eq!(installed.len(), 1);
    assert_eq!(installed[0].id, "paper");
    assert_eq!(installed[0].commit, c1);
    assert_eq!(installed[0].theme.label, "One");

    package(&f, "paper", "Two");
    package(&f, "ink", "Ink");
    put(&f, "broken/seeddesk-asset.toml", "not a manifest");
    let c2 = commit(&f);
    keep(&f.locations, 3);
    let kept = themes(&f);
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].id, "paper");
    assert_eq!(kept[0].commit, c1);
    assert_eq!(kept[0].theme.label, "One");
    assert_eq!(
        repo_meta(&f).commit,
        c1,
        "validation cache still reflects only the approved commit"
    );

    assert!(set_external(&f, None));
    keep(&f.locations, 4);
    let still_kept = themes(&f);
    assert_eq!(still_kept.len(), 1);
    assert_eq!(still_kept[0].commit, c1);

    approve_commit_from_clone(&f, &c2, 5);
    keep(&f.locations, 5);
    let updated = themes(&f);
    assert_eq!(updated.len(), 2);
    let by_id: BTreeMap<_, _> = updated
        .iter()
        .map(|entry| {
            (
                entry.id.as_str(),
                (entry.commit.as_str(), entry.theme.label.as_str()),
            )
        })
        .collect();
    assert_eq!(by_id["paper"], (c2.as_str(), "Two"));
    assert_eq!(by_id["ink"], (c2.as_str(), "Ink"));
}

#[test]
fn external_theme_installer_enforces_capability_ratchet_fail_closed() {
    let f = fixture_with_trust(RepositoryTrust::External);
    with_status(&f);
    package(&f, "paper", "One");
    let c1 = commit(&f);

    assert!(configuration::approve_commit(&f.locations, &f.name, &c1).unwrap());
    keep(&f.locations, 10);
    assert!(themes(&f).is_empty());
    assert!(holds::holds(&f.locations, &f.name).unwrap().is_empty());
    assert_ratchet_failed(&f, "No capability approval");

    approve_commit_from_clone(&f, &c1, 20);
    keep(&f.locations, 20);
    let installed = themes(&f);
    assert_eq!(installed.len(), 1);
    assert_eq!(installed[0].id, "paper");
    assert_eq!(installed[0].commit, c1);
    assert!(ratchet_report(&f).is_none());

    package(&f, "paper", "Two");
    package(&f, "ink", "Ink");
    let c2 = commit(&f);
    assert!(configuration::approve_commit(&f.locations, &f.name, &c2).unwrap());
    keep(&f.locations, 30);
    let preserved = themes(&f);
    assert_eq!(preserved.len(), 1);
    assert_eq!(preserved[0].id, "paper");
    assert_eq!(preserved[0].commit, c1);
    assert_ratchet_failed(&f, "ink");

    approve_commit_from_clone(&f, &c2, 40);
    keep(&f.locations, 40);
    assert_eq!(themes(&f).len(), 2);
    assert!(ratchet_report(&f).is_none());

    fs::remove_dir_all(f.clone.join("ink")).unwrap();
    package(&f, "paper", "Three");
    let c3 = commit(&f);
    assert!(configuration::approve_commit(&f.locations, &f.name, &c3).unwrap());
    keep(&f.locations, 50);
    let narrowed = themes(&f);
    assert_eq!(narrowed.len(), 1);
    assert_eq!(narrowed[0].id, "paper");
    assert_eq!(narrowed[0].commit, c3);
    assert_eq!(narrowed[0].theme.label, "Three");
    assert!(ratchet_report(&f).is_none());

    put(
        &f,
        "rogue/seeddesk-app.toml",
        "schema = 1\nid = \"rogue\"\ntitle = \"Rogue\"\n",
    );
    let c4 = commit(&f);
    assert!(configuration::approve_commit(&f.locations, &f.name, &c4).unwrap());
    keep(&f.locations, 60);
    let after_rogue = themes(&f);
    assert_eq!(after_rogue.len(), 1);
    assert_eq!(after_rogue[0].commit, c3);
    assert_ratchet_failed(&f, "rogue");
}

const PICTURE: &str = "<svg xmlns='http://www.w3.org/2000/svg'/>";
const SHADER: &str = "@fragment fn main() -> @location(0) vec4<f32> { return vec4<f32>(0.0); }";

fn bundled_theme(id: &str, label: &str) -> String {
    use seeddesk_ui::appearance::theme::{
        BundleAsset, BundleAssetKind, BundleMaterial, BundleMaterialRole, ThemeBundleSpec,
        BUNDLE_SCHEMA,
    };
    let mut theme = base_theme(id, label);
    theme.bundle = Some(ThemeBundleSpec {
        bundle_schema: BUNDLE_SCHEMA,
        assets: vec![BundleAsset {
            id: "logo".into(),
            kind: BundleAssetKind::Svg,
            path: "pictures/logo.svg".into(),
            sha256: bundle::sha256_hex(PICTURE.as_bytes()),
            max_bytes: 4096,
        }],
        materials: vec![BundleMaterial {
            id: "glow".into(),
            role: BundleMaterialRole::ScreenPost,
            wgsl_path: "materials/glow.wgsl".into(),
            sha256: bundle::sha256_hex(SHADER.as_bytes()),
            ping_pong_id: None,
            ping_pong_format: None,
            ping_pong_scale: None,
            read_ping_pong_id: None,
            quality_cost: 1,
            kept_under_reduce_motion: false,
            uniforms: [0.0; 16],
            uses_clock: false,
            uses_pointer: false,
            uses_rain: false,
            reads_screen: false,
        }],
        wasm: None,
        accent: None,
        background_image: None,
        fonts: seeddesk_ui::appearance::theme::BundleFonts::default(),
    });
    serde_json::to_string(&theme).unwrap()
}
#[track_caller]
fn bundled_package(f: &Fixture, id: &str, label: &str) {
    put(f, &format!("{id}/seeddesk-asset.toml"), THEME_MANIFEST);
    put(f, &format!("{id}/theme.json"), &bundled_theme(id, label));
    put(f, &format!("{id}/pictures/logo.svg"), PICTURE);
    put(f, &format!("{id}/materials/glow.wgsl"), SHADER);
}
fn bundle_of(f: &Fixture, id: &str, commit: &str) -> PathBuf {
    repository::bundle_dir(f.locations.home(), f.name.as_str(), id, commit)
}
fn entries(directory: &Path) -> Vec<String> {
    let mut names = match fs::read_dir(directory) {
        Ok(entries) => entries
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect::<Vec<_>>(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => panic!("{error}"),
    };
    names.sort();
    names
}
fn problems(f: &Fixture) -> Vec<String> {
    repo_meta(f).problems
}

#[test]
fn approving_an_external_program_installs_its_requests_without_granting_them() {
    let f = fixture_with_trust(RepositoryTrust::External);
    with_status(&f);
    package_with_module(&f, "moving", MODULE, built_from_source());
    put(
        &f,
        "moving/seeddesk-asset.toml",
        &format!("{THEME_MANIFEST}permissions = ['run_module', 'read_pointer']"),
    );
    let revision = commit(&f);
    keep(&f.locations, 1);
    assert!(themes(&f).is_empty());
    approve_commit_from_clone(&f, &revision, 2);
    keep(&f.locations, 3);
    let installed = themes(&f);
    assert_eq!(theme_ids(&installed), ["moving"]);
    assert_eq!(installed[0].commit, revision);
    assert_eq!(
        approval_record(&f).theme_modules["moving"],
        bundle::sha256_hex(MODULE)
    );
    let request = installed[0].request.as_ref().unwrap();
    assert!(request.run_module && request.read_pointer);
    assert!(!request.draw_overlay && !request.read_screen);
    assert!(
        approvals::theme_permissions::read_under_home(f.locations.home())
            .unwrap()
            .decisions()
            .is_empty()
    );
}

#[test]
fn installation_carries_only_the_committed_request_and_never_makes_a_decision() {
    let f = fixture();
    bundled_package(&f, "paper", "Bundled");
    let written = format!("{}\n", bundled_theme("paper", "Bundled"));
    put(&f, "paper/theme.json", &written);
    let declare = |permissions: &str| {
        put(
            &f,
            "paper/seeddesk-asset.toml",
            &format!("{THEME_MANIFEST}permissions = [{permissions}]\n"),
        );
    };
    declare("'draw_overlay'");
    let first = commit(&f);
    declare("'draw_overlay', 'read_screen'");
    let manifest = f.clone.join("paper/seeddesk-asset.toml");
    let draft = fs::read_to_string(&manifest).unwrap();
    let mut expected = repository::RequestedAccess {
        source_sha256: bundle::sha256_hex(written.as_bytes()),
        run_module: false,
        draw_overlay: true,
        read_screen: false,
        read_pointer: false,
        react_to_windows: false,
        deform_windows: false,
        link_controls: false,
    };
    let check = |pass, commit: &str, request: Option<&repository::RequestedAccess>| {
        assert_eq!(keep(&f.locations, pass), FETCH_INTERVAL);
        let installed = themes(&f);
        assert_eq!(theme_ids(&installed), ["paper"]);
        assert_eq!(installed[0].commit, commit);
        assert_eq!(installed[0].request.as_ref(), request);
        assert_eq!(
            fs::read_to_string(
                bundle_of(&f, "paper", commit).join(repository::BUNDLE_MANIFEST_FILE)
            )
            .unwrap(),
            written
        );
        assert!(!f.locations.theme_permissions().exists());
    };
    check(1, &first, Some(&expected));
    assert_eq!(fs::read_to_string(&manifest).unwrap(), draft);
    // Only the manifest changes. Reusing the previous request here would
    // let an installer cache hide a request for screen access.
    expected.read_screen = true;
    check(2, &commit(&f), Some(&expected));
    declare("'react_to_windows', 'deform_windows', 'link_controls'");
    expected.draw_overlay = false;
    expected.read_screen = false;
    expected.react_to_windows = true;
    expected.deform_windows = true;
    expected.link_controls = true;
    check(3, &commit(&f), Some(&expected));
    declare("");
    check(4, &commit(&f), None);
    put(&f, "paper/seeddesk-asset.toml", THEME_MANIFEST);
    check(5, &commit(&f), None);
}

#[test]
fn a_committed_bundle_materializes_its_exact_theme_and_files_privately() {
    let f = fixture();
    bundled_package(&f, "paper", "Bundled");
    let commit = commit(&f);
    put(&f, "paper/pictures/logo.svg", "uncommitted");
    assert_eq!(keep(&f.locations, 1), FETCH_INTERVAL);
    let installed = themes(&f);
    assert_eq!(installed.len(), 1);
    assert_eq!(installed[0].commit, commit);
    let target = bundle_of(&f, "paper", &commit);
    assert_eq!(
        fs::read_to_string(target.join(repository::BUNDLE_MANIFEST_FILE)).unwrap(),
        bundled_theme("paper", "Bundled"),
        "theme.json holds the exact committed source"
    );
    assert_eq!(
        fs::read_to_string(target.join("pictures/logo.svg")).unwrap(),
        PICTURE
    );
    assert_eq!(
        fs::read_to_string(target.join("materials/glow.wgsl")).unwrap(),
        SHADER
    );
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&target), 0o700);
    assert_eq!(mode(&target.join("pictures")), 0o700);
    assert_eq!(mode(&target.join("materials/glow.wgsl")), 0o600);
    assert_eq!(
        entries(target.parent().unwrap()),
        [commit],
        "no staging directory remains beside the bundle"
    );
    assert!(problems(&f).is_empty());
}

#[test]
fn unusable_bundle_files_reject_only_their_theme_and_leave_no_partial_directory() {
    let f = fixture();
    bundled_package(&f, "paper", "Good");
    bundled_package(&f, "missing", "Missing");
    fs::remove_file(f.clone.join("missing/materials/glow.wgsl")).unwrap();
    bundled_package(&f, "mismatch", "Mismatch");
    put(&f, "mismatch/pictures/logo.svg", "<svg/>");
    bundled_package(&f, "linked", "Linked");
    fs::remove_file(f.clone.join("linked/pictures/logo.svg")).unwrap();
    std::os::unix::fs::symlink(
        "../../paper/pictures/logo.svg",
        f.clone.join("linked/pictures/logo.svg"),
    )
    .unwrap();
    bundled_package(&f, "large", "Large");
    put(&f, "large/pictures/logo.svg", &" ".repeat(4097));
    let commit = commit(&f);
    assert_eq!(keep(&f.locations, 1), FETCH_INTERVAL);
    let installed = themes(&f);
    assert_eq!(theme_ids(&installed), ["paper"]);
    assert_eq!(
        entries(&repository::bundles_root(f.locations.home()).join(f.name.as_str())),
        ["paper"],
        "a rejected theme leaves no bundle directory, complete or partial"
    );
    let problems = problems(&f).join("\n");
    for expected in [
        "missing: The theme bundle file \"materials/glow.wgsl\"",
        "mismatch: The theme bundle file \"pictures/logo.svg\" does not match the SHA-256",
        "linked: The theme bundle file \"pictures/logo.svg\"",
        "large: The theme bundle file \"pictures/logo.svg\"",
    ] {
        assert!(problems.contains(expected), "{expected} in {problems}");
    }
    assert!(bundle_of(&f, "paper", &commit).is_dir());
}

#[test]
fn a_broken_bundle_update_keeps_the_last_good_version_and_its_directory() {
    let f = fixture();
    bundled_package(&f, "paper", "First");
    let first = commit(&f);
    keep(&f.locations, 1);
    put(&f, "paper/theme.json", &bundled_theme("paper", "Second"));
    put(&f, "paper/pictures/logo.svg", "<svg>changed</svg>");
    let second = commit(&f);
    assert_eq!(keep(&f.locations, 2), FETCH_INTERVAL);
    let installed = themes(&f);
    assert_eq!(installed[0].commit, first);
    assert_eq!(installed[0].theme.label, "First");
    assert!(problems(&f)[0].contains("does not match the SHA-256"));
    assert!(bundle_of(&f, "paper", &first).is_dir());
    assert!(!bundle_of(&f, "paper", &second).exists());
    assert_eq!(
        fs::read_to_string(bundle_of(&f, "paper", &first).join("pictures/logo.svg")).unwrap(),
        PICTURE
    );
    // Repairing the file in a later commit installs it: the package's whole
    // tree is the cache key, not only its manifest and theme file.
    put(&f, "paper/pictures/logo.svg", PICTURE);
    let third = commit(&f);
    keep(&f.locations, 3);
    let installed = themes(&f);
    assert_eq!(installed[0].commit, third);
    assert_eq!(installed[0].theme.label, "Second");
    assert_eq!(
        entries(bundle_of(&f, "paper", &third).parent().unwrap()),
        [third]
    );
}

#[test]
fn upgrades_and_removed_repositories_collect_retired_bundle_directories() {
    let f = fixture();
    bundled_package(&f, "paper", "First");
    let first = commit(&f);
    keep(&f.locations, 1);
    put(&f, "README.md", "unrelated");
    commit(&f);
    keep(&f.locations, 2);
    assert!(
        bundle_of(&f, "paper", &first).is_dir(),
        "an unchanged package keeps its installed commit and bundle"
    );
    let root = repository::bundles_root(f.locations.home());
    fs::create_dir_all(
        root.join(f.name.as_str())
            .join("paper/.staging-interrupted"),
    )
    .unwrap();
    fs::create_dir_all(root.join("gone-repository/old").join("c".repeat(40))).unwrap();
    seeddesk_atomic_file::write(root.join("stray-file"), "stray").unwrap();
    put(&f, "paper/theme.json", &bundled_theme("paper", "Upgraded"));
    let upgraded = commit(&f);
    keep(&f.locations, 3);
    assert_eq!(entries(&root), [f.name.to_string()]);
    assert_eq!(
        entries(bundle_of(&f, "paper", &upgraded).parent().unwrap()),
        [upgraded]
    );
    configuration::remove(&f.locations, &f.name).unwrap();
    assert_eq!(keep(&f.locations, 4), FETCH_INTERVAL);
    assert!(themes(&f).is_empty());
    assert!(entries(&root).is_empty());
}

#[test]
fn a_removed_bundle_directory_is_materialized_again_although_the_cache_is_settled() {
    let f = fixture();
    bundled_package(&f, "paper", "Bundled");
    package(&f, "plain", "No bundle");
    let commit = commit(&f);
    keep(&f.locations, 1);
    let target = bundle_of(&f, "paper", &commit);
    let attempt = repo_meta(&f);
    let catalogue = read_catalogue(&f.locations).unwrap();
    let validator = listed(RepositoryTrust::CoDev, None).validator();
    let settled = || {
        attempt_is_settled(
            &attempt,
            &commit,
            &validator,
            &catalogue,
            &f.name,
            f.locations.home(),
        )
    };
    assert!(settled());
    fs::remove_dir_all(&target).unwrap();
    assert!(!settled(), "a missing bundle unsettles the repository");
    assert_eq!(keep(&f.locations, 2), FETCH_INTERVAL);
    assert_eq!(
        fs::read_to_string(target.join("materials/glow.wgsl")).unwrap(),
        SHADER
    );
    assert_eq!(repo_meta(&f), attempt);
    seeddesk_atomic_file::write(target.join("pictures/logo.svg"), "damaged").unwrap();
    fs::remove_file(target.join(repository::BUNDLE_MANIFEST_FILE)).unwrap();
    keep(&f.locations, 3);
    assert_eq!(
        fs::read_to_string(target.join("pictures/logo.svg")).unwrap(),
        PICTURE
    );
    assert_eq!(entries(target.parent().unwrap()), [commit]);
}

/// A PNG of `width`×`height` pixels by its header, padded to `len` bytes:
/// all the header checks read.
fn png(width: u32, height: u32, len: usize) -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    bytes.extend(13_u32.to_be_bytes());
    bytes.extend(b"IHDR");
    bytes.extend(width.to_be_bytes());
    bytes.extend(height.to_be_bytes());
    bytes.extend([8, 6, 0, 0, 0, 0, 0, 0, 0]);
    bytes.resize(len.max(bytes.len()), 0);
    bytes
}

fn commit_textured(f: &Fixture, texture: &[u8]) -> String {
    put_textured(f, "large", texture);
    commit(f)
}

fn textured_theme(id: &str, texture: &[u8]) -> Theme {
    use seeddesk_ui::appearance::theme::{
        BundleAsset, BundleAssetKind, ThemeBundleSpec, BUNDLE_SCHEMA,
    };
    let mut theme = base_theme(id, id);
    theme.bundle = Some(ThemeBundleSpec {
        bundle_schema: BUNDLE_SCHEMA,
        assets: vec![BundleAsset {
            id: "backdrop".into(),
            kind: BundleAssetKind::Texture,
            path: "textures/backdrop.png".into(),
            sha256: bundle::sha256_hex(texture),
            max_bytes: texture.len() as u64,
        }],
        materials: Vec::new(),
        wasm: None,
        accent: None,
        background_image: None,
        fonts: seeddesk_ui::appearance::theme::BundleFonts::default(),
    });
    theme
}

fn put_textured(f: &Fixture, id: &str, texture: &[u8]) {
    put(f, &format!("{id}/seeddesk-asset.toml"), THEME_MANIFEST);
    put(
        f,
        &format!("{id}/theme.json"),
        &serde_json::to_string(&textured_theme(id, texture)).unwrap(),
    );
    let path = f.clone.join(format!("{id}/textures/backdrop.png"));
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    seeddesk_atomic_file::write(&path, texture).unwrap();
}

fn installed_only_from_a_co_developed_repository(texture: &[u8], problem: &str) {
    for trust in [RepositoryTrust::External, RepositoryTrust::CoDev] {
        let f = fixture_with_trust(trust);
        let commit = commit_textured(&f, texture);
        if trust.is_external() {
            approve_commit_from_clone(&f, &commit, 1);
        }
        keep(&f.locations, 1);
        let installed = themes(&f);
        if trust.is_external() {
            assert!(installed.is_empty(), "{installed:?}");
            assert!(!bundle_of(&f, "large", &commit).exists());
            assert_eq!(problems(&f), [format!("large: {problem}")]);
        } else {
            assert_eq!(
                installed.len(),
                1,
                "a co-developed theme keeps the default budgets"
            );
            assert_eq!(
                fs::read(bundle_of(&f, "large", &commit).join("textures/backdrop.png")).unwrap(),
                texture
            );
            assert!(problems(&f).is_empty());
        }
    }
}

#[test]
fn an_external_repository_theme_is_installed_only_within_the_strict_budgets() {
    // 9 MiB: within a texture's default 16 MiB, beyond the strict 8 MiB the
    // renderer holds a theme from an external repository to.
    installed_only_from_a_co_developed_repository(
        &png(16, 16, 9 * 1024 * 1024),
        "The theme bundle file \"textures/backdrop.png\" holds 9 MiB, more than the 8 MiB a \
         texture in a theme from an external repository may hold.",
    );
}

#[test]
fn an_external_repository_theme_is_installed_only_within_the_strict_dimensions() {
    // A few bytes on disk, 4096×4096 pixels by its header: within every file
    // size, beyond the 2048 pixels a side the renderer allows a theme from an
    // external repository.
    installed_only_from_a_co_developed_repository(
        &png(4096, 4096, 64),
        "The theme bundle file \"textures/backdrop.png\" was refused: the image is 4096x4096, \
         beyond the 2048 pixel dimension limit. A theme from an external repository is held to \
         tighter limits than SeedDesk's own themes.",
    );
}

#[test]
fn a_theme_installed_under_another_trust_is_removed_when_it_no_longer_fits() {
    // Once a co-developed repo becomes external, its 9 MiB texture exceeds the 8 MiB external
    // limit; last-working-version retention must remove it whether approved or not.
    for approve in [true, false] {
        let f = fixture();
        with_status(&f);
        let commit = commit_textured(&f, &png(16, 16, 9 * 1024 * 1024));
        keep(&f.locations, 1);
        assert_eq!(themes(&f).len(), 1);
        assert!(bundle_of(&f, "large", &commit).is_dir());

        assert!(set_external(&f, None));
        if approve {
            approve_commit_from_clone(&f, &commit, 2);
        }
        keep(&f.locations, 2);
        // Tests running beside this one may have removed the same commit's.
        let line = logged("asset_themes_removed_beyond_trust", &commit)
            .pop()
            .unwrap();
        let (reason, _) = outside_text(&line, "reason", "backdrop.png");
        assert!(reason.contains("holds 9 MiB"), "{reason}");
        assert!(themes(&f).is_empty(), "approved: {approve}");
        assert!(
            !bundle_of(&f, "large", &commit).exists(),
            "approved: {approve}"
        );
        let reported = themes_detail(&f);
        assert!(
            reported.contains(
                "large: The installed theme was removed because it no longer fits SeedDesk's \
                 limits for its repository: The theme bundle file \"textures/backdrop.png\" \
                 holds 9 MiB, more than the 8 MiB a texture in a theme from an external \
                 repository may hold."
            ),
            "approved: {approve}: {reported}"
        );
    }
}

#[test]
fn themes_are_installed_with_the_trust_the_broker_applies_them_with() {
    let commit = "0123456789abcdef0123456789abcdef01234567";
    let other = "fedcba9876543210fedcba9876543210fedcba98";
    let record = |commit: &str, module: &str| {
        ApprovedRepository::new(
            commit,
            seeddesk_asset_repositories::RiskLevel::IsolatedOffline,
            BTreeMap::new(),
            BTreeSet::from(["neon".to_owned(), "plain".to_owned()]),
            1,
        )
        .unwrap()
        .with_theme_modules(BTreeMap::from([("neon".to_owned(), module.to_owned())]))
        .unwrap()
    };
    let module = "ab".repeat(32);
    let approved = record(commit, &module);
    let moved = record(other, &module);
    let changed = record(commit, &"cd".repeat(32));
    let external = |approved_commit, record| Listed {
        trust: RepositoryTrust::External,
        approved_commit,
        record,
        readable: Readable::All,
    };
    for (listed, theme, at, expected) in [
        (
            external(Some(commit), Some(&approved)),
            "neon",
            commit,
            true,
        ),
        (
            external(Some(commit), Some(&approved)),
            "plain",
            commit,
            false,
        ),
        (
            external(Some(commit), Some(&approved)),
            "neon",
            other,
            false,
        ),
        (
            external(Some(commit), Some(&approved)),
            "neon",
            &commit[..10],
            false,
        ),
        (external(None, Some(&approved)), "neon", commit, false),
        (external(Some(commit), None), "neon", commit, false),
        (external(Some(commit), Some(&moved)), "neon", commit, false),
        (external(Some(other), Some(&approved)), "neon", other, false),
    ] {
        assert_eq!(
            listed.trust_of(theme, at),
            WasmTrustContext::ExternalRepository {
                approved_module: expected.then(|| ModuleDigest::parse(&module).unwrap()),
                sighted: false,
            },
            "{listed:?} {theme} at {at}"
        );
    }
    assert_eq!(
        listed(RepositoryTrust::CoDev, None).trust_of("neon", commit),
        CO_DEV
    );
    // A change of trust, of the approved commit or of an approved program
    // makes every earlier attempt stale.
    let validators = [
        listed(RepositoryTrust::CoDev, None),
        listed(RepositoryTrust::External, None),
        listed(RepositoryTrust::External, Some(commit)),
        listed(RepositoryTrust::External, Some(other)),
        external(Some(commit), Some(&approved)),
        external(Some(commit), Some(&changed)),
    ]
    .map(|listed| listed.validator());
    assert_eq!(
        validators.iter().collect::<BTreeSet<_>>().len(),
        validators.len()
    );
    assert_eq!(
        validators[4],
        external(Some(commit), Some(&approved)).validator()
    );
}

#[track_caller]
fn package_with_module(
    f: &Fixture,
    id: &str,
    module: &[u8],
    origin: seeddesk_ui::appearance::theme::WasmOriginPolicy,
) {
    use seeddesk_ui::appearance::theme::{BundleWasmModule, WasmDecorationLayer};
    bundled_package(f, id, id);
    let mut theme: Theme = serde_json::from_str(&bundled_theme(id, id)).unwrap();
    theme.bundle.as_mut().unwrap().wasm = Some(BundleWasmModule {
        path: "module.wasm".into(),
        sha256: bundle::sha256_hex(module),
        max_fuel_per_frame: 500_000,
        max_memory_bytes: 65_536,
        origin,
        uses_pointer: false,
        deforms_windows: false,
        chrome_slots: Vec::new(),
        links_controls: false,
        allowed_layers: vec![WasmDecorationLayer::Background],
    });
    put(
        f,
        &format!("{id}/theme.json"),
        &serde_json::to_string(&theme).unwrap(),
    );
    seeddesk_atomic_file::write(f.clone.join(format!("{id}/module.wasm")), module).unwrap();
}

const MODULE: &[u8] = b"\0asm\x01\0\0\0";

fn built_from_source() -> seeddesk_ui::appearance::theme::WasmOriginPolicy {
    seeddesk_ui::appearance::theme::WasmOriginPolicy::HermeticSourceBuild {
        source_manifest: "module/Cargo.toml".into(),
        toolchain_pin: "1.95.0".into(),
        source_sha256: "0".repeat(64),
    }
}

fn installed(f: &Fixture) -> BTreeMap<String, String> {
    themes(f)
        .into_iter()
        .map(|theme| (theme.id, theme.commit))
        .collect()
}

#[track_caller]
fn themes_report(f: &Fixture) -> seeddesk_asset_repositories::status::Report {
    repo_report(&f.locations, &f.name, "themes").unwrap()
}

#[track_caller]
fn report(f: &Fixture) -> (bool, String) {
    let report = themes_report(f);
    (report.failed, report.detail.unwrap_or_default())
}

#[track_caller]
fn themes_detail(f: &Fixture) -> String {
    themes_report(f).detail.unwrap_or_default()
}

#[track_caller]
fn with_status(f: &Fixture) {
    mark_clone_ready(&f.locations, &f.name, "https://example.invalid/assets.git");
}

const REMOVED: &str = "moving: The installed theme was removed because ";

#[track_caller]
fn says_removed(f: &Fixture, why: &str) {
    let report = themes_report(f);
    let detail = report.detail.unwrap_or_default();
    let line = format!("{REMOVED}{why}");
    assert!(report.failed && detail.contains(&line), "{why}: {detail}");
    assert!(report.message.contains(&line), "{why}: {}", report.message);
}

#[test]
fn an_approved_external_module_is_installed_and_withdrawing_the_approval_removes_it() {
    let precompiled = seeddesk_ui::appearance::theme::WasmOriginPolicy::PrecompiledWithApproval {
        artifact_sha256: bundle::sha256_hex(MODULE),
        source_url: "https://example.invalid/module.wasm".into(),
    };
    for origin in [built_from_source(), precompiled] {
        let f = fixture_with_trust(RepositoryTrust::External);
        with_status(&f);
        // "plain" brings a bundle without a module, which the approval of a
        // program never decides.
        bundled_package(&f, "plain", "Plain");
        package_with_module(&f, "moving", MODULE, origin);
        let first = commit(&f);

        keep(&f.locations, 1);
        assert!(installed(&f).is_empty());

        approve_commit_from_clone(&f, &first, 2);
        keep(&f.locations, 2);
        let both = BTreeMap::from([
            ("moving".to_owned(), first.clone()),
            ("plain".to_owned(), first.clone()),
        ]);
        assert_eq!(installed(&f), both);
        assert_eq!(
            fs::read(bundle_of(&f, "moving", &first).join("module.wasm")).unwrap(),
            MODULE
        );
        assert!(problems(&f).is_empty());

        let record = metadata::read(&f.locations).unwrap();
        keep(&f.locations, 3);
        assert_eq!(installed(&f), both);
        assert_eq!(metadata::read(&f.locations).unwrap(), record);

        let without = BTreeMap::from([("plain".to_owned(), first.clone())]);
        assert!(set_external(&f, None));
        keep(&f.locations, 4);
        assert_eq!(installed(&f), without);
        assert!(!bundle_of(&f, "moving", &first).exists());
        says_removed(&f, "no commit of its repository is approved");
        let (_, detail) = report(&f);
        assert!(!detail.contains("limits"), "{detail}");

        approve_commit_from_clone(&f, &first, 5);
        keep(&f.locations, 5);
        assert_eq!(installed(&f), both);
        assert_eq!(report(&f), (false, String::new()));

        let approvals = f.locations.approvals();
        let written = fs::read(&approvals).unwrap();
        seeddesk_atomic_file::write(&approvals, "not a record").unwrap();
        keep(&f.locations, 6);
        assert_eq!(installed(&f), without);
        says_removed(&f, "SeedDesk cannot read what you approved");
        seeddesk_atomic_file::write(&approvals, written).unwrap();
        keep(&f.locations, 7);
        assert_eq!(installed(&f), both);

        let programs = f.locations.theme_modules();
        let written = fs::read(&programs).unwrap();
        seeddesk_atomic_file::write(&programs, "not a file of programs").unwrap();
        keep(&f.locations, 8);
        assert_eq!(installed(&f), without);
        says_removed(
            &f,
            "SeedDesk cannot read which small programs of themes you approved",
        );
        assert!(problems(&f)
            .iter()
            .any(|problem| problem.contains("app-repository-theme-modules.json")));
        seeddesk_atomic_file::write(&programs, written).unwrap();
        keep(&f.locations, 9);
        assert_eq!(installed(&f), both);

        let record = approval_record(&f);
        edit_approval(&f, |entry| entry.commit = "f".repeat(40));
        keep(&f.locations, 10);
        assert_eq!(installed(&f), without);
        says_removed(
            &f,
            "SeedDesk has no record of you approving the commit its repository is listed with",
        );
        approvals::record(&f.locations, &f.name, record).unwrap();
        keep(&f.locations, 11);
        assert_eq!(installed(&f), both);

        configuration::remove(&f.locations, &f.name).unwrap();
        keep(&f.locations, 12);
        assert!(installed(&f).is_empty());
    }
}

#[test]
fn an_approval_without_the_programs_digest_installs_every_other_theme() {
    let f = fixture_with_trust(RepositoryTrust::External);
    bundled_package(&f, "plain", "Plain");
    package_with_module(&f, "moving", MODULE, built_from_source());
    let approved = commit(&f);
    approve_commit_from_clone(&f, &approved, 1);
    let with = approval_record(&f);
    assert_eq!(
        with.theme_modules,
        BTreeMap::from([("moving".to_owned(), bundle::sha256_hex(MODULE))])
    );
    edit_approval(&f, |entry| entry.theme_modules.clear());
    keep(&f.locations, 2);
    assert_eq!(
        installed(&f),
        BTreeMap::from([("plain".to_owned(), approved.clone())])
    );
    let found = problems(&f);
    assert!(
        found.len() == 1
            && found[0].starts_with("moving: The theme brings a small program")
            && found[0].contains("SeedDesk has no record of you approving it"),
        "{found:?}"
    );
    edit_approval(&f, |entry| {
        entry.theme_modules = BTreeMap::from([("moving".to_owned(), "c".repeat(64))]);
    });
    keep(&f.locations, 3);
    assert_eq!(installed(&f).len(), 1);
    let found = problems(&f);
    assert!(
        found.len() == 1 && found[0].contains("a record of you approving another small program"),
        "{found:?}"
    );
    approvals::record(&f.locations, &f.name, with).unwrap();
    keep(&f.locations, 4);
    assert_eq!(installed(&f).len(), 2);
}

#[test]
fn a_removed_theme_is_told_what_its_approval_lacks() {
    for (modules, why) in [
        (
            None,
            "SeedDesk has no record of you approving the small program it brings",
        ),
        (
            Some("c".repeat(64)),
            "SeedDesk has a record of you approving another small program than the one it brings",
        ),
    ] {
        let (f, _approved) = external_with_approved_moving_module();
        assert_eq!(installed(&f).len(), 1);
        edit_approval(&f, |record| {
            record.theme_modules = modules
                .map(|module| ("moving".to_owned(), module))
                .into_iter()
                .collect();
        });
        keep(&f.locations, 2);
        assert!(installed(&f).is_empty());
        says_removed(&f, why);
    }
}

/// Update approvals are written before the clone moves, so a concurrent pass leaves the theme
/// installed to avoid spurious removal/failure; the broker already stops the old program per-commit
/// (`a_changed_approval_reaches_the_daemon_of_every_device`).
#[test]
fn a_theme_with_a_program_waits_for_its_update_until_the_clone_reaches_it() {
    let f = fixture_with_trust(RepositoryTrust::External);
    with_status(&f);
    package_with_module(&f, "moving", MODULE, built_from_source());
    package_with_module(&f, "going", MODULE, built_from_source());
    bundled_package(&f, "plain", "Plain");
    let first = commit(&f);
    approve_commit_from_clone(&f, &first, 1);
    keep(&f.locations, 1);
    let before = installed(&f);
    assert_eq!(before.len(), 3);

    package_with_module(&f, "moving", &changed_module(), built_from_source());
    fs::remove_dir_all(f.clone.join("going")).unwrap();
    let second = commit(&f);
    approve_commit_from_clone(&f, &second, 2);
    reset_hard(&f, &first);

    for pass in 2..5 {
        keep(&f.locations, pass);
        assert_eq!(installed(&f), before, "pass {pass}");
        assert!(bundle_of(&f, "moving", &first).exists());
        let report = themes_report(&f);
        let detail = report.detail.unwrap_or_default();
        assert!(!report.failed, "{detail}");
        for id in ["going", "moving"] {
            let line = format!("{id}: The installed theme stays until the commit you approved");
            assert!(detail.contains(&line), "{detail}");
            assert!(report.message.contains(&line), "{}", report.message);
        }
        assert!(!detail.contains("plain"), "{detail}");
        if pass == 2 {
            let shader = bundle_of(&f, "moving", &first).join("materials/glow.wgsl");
            fs::set_permissions(&shader, fs::Permissions::from_mode(0o600)).unwrap();
            seeddesk_atomic_file::write(&shader, SHADER.replace("0.0", "1.0")).unwrap();
        }
    }

    reset_hard(&f, &second);
    keep(&f.locations, 5);
    let after = BTreeMap::from([
        ("moving".to_owned(), second.clone()),
        ("plain".to_owned(), second.clone()),
    ]);
    assert_eq!(installed(&f), after);
    assert_eq!(report(&f), (false, String::new()));

    put(&f, "later.txt", "a later commit");
    let third = commit(&f);
    approve_commit_from_clone(&f, &third, 6);
    reset_hard(&f, &second);
    keep(&f.locations, 6);
    assert_eq!(installed(&f), after);
    set_external(&f, None);
    keep(&f.locations, 7);
    assert_eq!(
        installed(&f),
        BTreeMap::from([("plain".to_owned(), second.clone())])
    );
    says_removed(&f, "no commit of its repository is approved");
}

/// An approval replaces three files, one after another: a pass in between
/// does nothing at all, and one after it finds the whole. A change that was
/// broken off in between lets no program run, and says what is missing.
#[test]
fn a_pass_never_acts_on_an_approval_half_written() {
    use seeddesk_asset_repositories::{lock::configuration_lock, snapshot};
    let (f, first) = external_with_approved_moving_module();
    let before = installed(&f);
    assert_eq!(before.len(), 1);
    let files = approval_files(&f);
    let read = || files.clone().map(|file| fs::read(file).unwrap());
    let write = |index: usize, bytes: &[Vec<u8>; 3]| {
        seeddesk_atomic_file::write(&files[index], &bytes[index]).unwrap();
    };
    let of_first = read();
    package_with_module(&f, "moving", &changed_module(), built_from_source());
    let second = commit(&f);
    approve_commit_from_clone(&f, &second, 2);
    let of_second = read();
    reset_hard(&f, &first);
    for index in 0..3 {
        write(index, &of_first);
    }

    let held = lock::acquire(
        &configuration_lock(&f.locations),
        LockPurpose::ConfigurationWrite,
        Wait::Yes,
    )
    .unwrap();
    for index in 0..3 {
        write(index, &of_second);
        let next = keep_unless_changing(&f.locations, 3, Wait::No);
        assert_eq!(installed(&f), before, "after write {index}");
        assert_eq!(report(&f), (false, String::new()), "after write {index}");
        assert_eq!(next, BUSY_RETRY, "after write {index}");
        assert!(snapshot::read(&f.locations, Wait::No).unwrap().is_none());
    }
    drop(held);
    keep(&f.locations, 4);
    assert_eq!(installed(&f), before, "waiting for the clone");
    assert!(!report(&f).0);
    reset_hard(&f, &second);
    keep(&f.locations, 5);
    assert_eq!(
        installed(&f),
        BTreeMap::from([("moving".to_owned(), second.clone())])
    );
    assert_eq!(report(&f), (false, String::new()));

    for (written, why) in [
        (
            1,
            "SeedDesk has no record of you approving the small program it brings",
        ),
        (
            2,
            "SeedDesk has no record of you approving the commit its repository is listed with",
        ),
    ] {
        reset_hard(&f, &first);
        for index in 0..3 {
            write(index, &of_first);
        }
        keep(&f.locations, 6);
        assert_eq!(installed(&f), before);
        for index in 0..written {
            write(index, &of_second);
        }
        keep(&f.locations, 7);
        assert!(installed(&f).is_empty(), "broken off after {written}");
        says_removed(&f, why);
    }
}

#[test]
fn a_pass_leaves_a_repository_whose_approval_changed_meanwhile_as_it_was() {
    let (f, _first) = external_with_approved_moving_module();
    let files = approval_files(&f);
    let approved = files.clone().map(|file| fs::read(file).unwrap());
    let state = || {
        (
            themes(&f),
            metadata::read(&f.locations).unwrap(),
            report(&f),
            // Renewed by every pass, so only that it is held.
            holds::holds(&f.locations, &f.name).unwrap().len(),
        )
    };
    let before = state();
    let run_reread = |now: u64, reread: &mut dyn FnMut() -> io::Result<snapshot::Snapshot>| {
        for (file, bytes) in files.iter().zip(&approved) {
            seeddesk_atomic_file::write(file, bytes).unwrap();
        }
        fs::remove_file(&files[0]).unwrap();
        let held = acquire_install_lock(&f);
        let read = snapshot::read_whole(&f.locations).unwrap();
        install(&f.locations, read, &held, now, reread, &mut |_| {
            anyhow::bail!("no preview is shown")
        })
        .unwrap();
    };
    // The pass reads the program as not approved, which alone would take the
    // theme out; by its turn at the repository it is approved again, or the
    // approval is withdrawn or unreadable, or the repository gone.
    let changes: [&dyn Fn(); 5] = [
        &|| seeddesk_atomic_file::write(&files[0], &approved[0]).unwrap(),
        &|| {
            set_external(&f, None);
        },
        &|| seeddesk_atomic_file::write(&files[1], "not a record").unwrap(),
        &|| seeddesk_atomic_file::write(&files[2], "not a list").unwrap(),
        &|| {
            configuration::remove(&f.locations, &f.name).unwrap();
        },
    ];
    for (index, change) in changes.into_iter().enumerate() {
        run_reread(2, &mut || {
            change();
            snapshot::read_whole(&f.locations)
        });
        assert_eq!(state(), before, "change {index}");
    }
    run_reread(3, &mut || Err(io::Error::other("no lock")));
    assert_eq!(state(), before);
}

#[test]
fn a_commit_no_longer_approved_is_superseded_rather_than_refused() {
    use super::super::{verify_external_capability_approval as verify, Verified};
    let f = fixture_with_trust(RepositoryTrust::External);
    package(&f, "paper", "One");
    let first = commit(&f);
    let verify = |commit: &str| verify(&f.locations, &f.clone, &f.name, commit);
    approve_commit_from_clone(&f, &first, 1);
    assert_eq!(verify(&first), Ok(Verified::Approved));
    fs::remove_dir_all(f.clone.join("paper")).unwrap();
    put(&f, "later.txt", "a later commit");
    let second = commit(&f);
    approve_commit_from_clone(&f, &second, 2);
    assert_eq!(verify(&first), Ok(Verified::Superseded));
    assert_eq!(verify(&second), Ok(Verified::Approved));
    set_external(&f, Some(&first));
    assert!(verify(&first).unwrap_err().contains("paper"));
    seeddesk_atomic_file::write(f.locations.configuration(), "not a list").unwrap();
    assert_eq!(verify(&first), Ok(Verified::Superseded));
}

#[test]
fn waiting_for_an_update_excuses_nothing_but_the_program() {
    for unreadable in [false, true] {
        let f = fixture_with_trust(RepositoryTrust::CoDev);
        with_status(&f);
        package_with_module(&f, "moving", MODULE, built_from_source());
        if !unreadable {
            // Past the strict megabyte a module of an external theme may hold.
            package_with_module(
                &f,
                "moving",
                &padded_module(1024 * 1024 + 1),
                built_from_source(),
            );
        }
        let first = commit(&f);
        keep(&f.locations, 1);
        assert_eq!(installed(&f).len(), 1);
        put(&f, "later.txt", "a later commit");
        let second = commit(&f);
        set_external(&f, None);
        approve_commit_from_clone(&f, &second, 2);
        reset_hard(&f, &first);
        if unreadable {
            seeddesk_atomic_file::write(f.locations.approvals(), "not a record").unwrap();
        }
        keep(&f.locations, 2);
        assert!(installed(&f).is_empty(), "unreadable: {unreadable}");
    }
}

#[test]
fn updating_a_theme_with_a_program_reports_no_removal() {
    let (f, _first) = external_with_approved_moving_module();
    assert_eq!(report(&f), (false, String::new()));

    package_with_module(&f, "moving", &changed_module(), built_from_source());
    let second = commit(&f);
    approve_commit_from_clone(&f, &second, 2);
    keep(&f.locations, 2);
    assert_eq!(
        installed(&f),
        BTreeMap::from([("moving".to_owned(), second.clone())])
    );
    assert_eq!(report(&f), (false, String::new()));

    seeddesk_atomic_file::write(f.clone.join("moving/materials/glow.wgsl"), "damaged").unwrap();
    let third = commit(&f);
    approve_commit_from_clone(&f, &third, 3);
    keep(&f.locations, 3);
    assert!(installed(&f).is_empty());
    says_removed(
        &f,
        "it brings a small program, which runs only from the commit you approved, and its \
         version from that commit was not installed.",
    );
    let (_, detail) = report(&f);
    assert!(
        detail.contains("moving: The theme bundle file \"materials/glow.wgsl\""),
        "{detail}"
    );
    assert!(!detail.contains("Approve"), "{detail}");
}

/// A commit whose program could not be read just then is not inspected: it is
/// neither cached as bringing none nor offered, and inspected again later.
/// What it was approved for before does not wait for that.
#[test]
fn a_program_git_could_not_read_leaves_its_commit_uninspected() {
    let f = fixture_with_trust(RepositoryTrust::External);
    package_with_module(&f, "moving", MODULE, built_from_source());
    let commit = commit(&f);
    approve_commit_from_clone(&f, &commit, 1);
    let configuration = configuration::read(&f.locations).unwrap();
    let entry = configuration.repository(&f.name).unwrap();
    let inspected = || {
        let checkout = super::super::Checkout {
            url: entry.url.clone(),
            branch: "trunk".into(),
            head: Some(commit.clone()),
            upstream: None,
        };
        super::super::desired_candidate_profile(
            &f.locations,
            entry,
            &f.clone,
            &checkout,
            false,
            None,
        )
    };
    let blob = git_at(&f.clone, &["rev-parse", "HEAD:moving/module.wasm"]);
    let blob = blob.trim();
    let object = f
        .clone
        .join(".git/objects")
        .join(&blob[..2])
        .join(&blob[2..]);
    let aside = f.clone.join(".git/aside");
    fs::rename(&object, &aside).unwrap();
    assert_eq!(inspected(), None);
    super::super::verify_external_capability_approval(&f.locations, &f.clone, &f.name, &commit)
        .unwrap();
    fs::rename(&aside, &object).unwrap();
    assert_eq!(
        inspected().unwrap().profile.theme_modules,
        BTreeMap::from([("moving".to_owned(), bundle::sha256_hex(MODULE))])
    );
}

#[test]
fn a_program_that_cannot_be_approved_is_refused_for_its_own_reason() {
    let large = padded_module(1024 * 1024 + 1);
    let larger = padded_module(2 * 1024 * 1024 + 1);
    for (module, refused) in [
        (
            large.as_slice(),
            "more than the 1 MiB the WebAssembly module of a theme from an external repository",
        ),
        (larger.as_slice(), "exceeds its size limit"),
        (
            b"version https://git-lfs.github.com/spec/v1\noid sha256:0\n",
            "only a Git LFS pointer",
        ),
        (b"not a module", "damaged or not in a supported format"),
    ] {
        let f = fixture_with_trust(RepositoryTrust::External);
        package_with_module(&f, "moving", module, built_from_source());
        let approved = commit(&f);
        approve_commit_from_clone(&f, &approved, 1);
        assert!(approval_record(&f).theme_modules.is_empty());
        keep(&f.locations, 1);
        assert!(installed(&f).is_empty(), "{refused}");
        let problems = problems(&f);
        assert!(
            problems.len() == 1 && problems[0].contains(refused) && !problems[0].contains("pprove"),
            "{refused}: {problems:?}"
        );
    }
    let f = fixture_with_trust(RepositoryTrust::External);
    package_with_module(&f, "moving", MODULE, built_from_source());
    let theme = fs::read_to_string(f.clone.join("moving/theme.json")).unwrap();
    put(
        &f,
        "moving/theme.json",
        &theme.replace("module.wasm", "a:module.wasm"),
    );
    fs::rename(
        f.clone.join("moving/module.wasm"),
        f.clone.join("moving/a:module.wasm"),
    )
    .unwrap();
    let approved = commit(&f);
    approve_commit_from_clone(&f, &approved, 1);
    keep(&f.locations, 1);
    let problems = problems(&f);
    assert!(
        problems.len() == 1 && problems[0].contains("has a name SeedDesk does not accept"),
        "{problems:?}"
    );
}

#[test]
fn an_approved_external_module_is_held_to_the_strict_budgets_and_its_own_checks() {
    use seeddesk_ui::appearance::theme::WasmOriginPolicy;
    // Past the strict megabyte, within the default two: never offered for
    // approval, and held to the limit even were it approved.
    let large = padded_module(1024 * 1024 + 1);
    for (module, origin, refused) in [
        (
            large.as_slice(),
            built_from_source(),
            "more than the 1 MiB the WebAssembly module of a theme from an external repository",
        ),
        (
            b"not a module".as_slice(),
            built_from_source(),
            "module.wasm",
        ),
        (MODULE, WasmOriginPolicy::BuiltIn, "built into SeedDesk"),
    ] {
        let f = fixture_with_trust(RepositoryTrust::External);
        package_with_module(&f, "moving", module, origin);
        let approved = commit(&f);
        approve_commit_from_clone(&f, &approved, 1);
        edit_approval(&f, |record| {
            record.theme_modules =
                BTreeMap::from([("moving".to_owned(), bundle::sha256_hex(module))]);
        });
        keep(&f.locations, 1);
        assert!(installed(&f).is_empty(), "{refused}");
        let problems = problems(&f);
        assert!(
            problems.len() == 1 && problems[0].contains(refused),
            "{refused}: {problems:?}"
        );
    }
}

#[test]
fn a_kept_theme_checked_again_is_read_once_per_validator() {
    let (f, approved) = external_with_kept_paper_behind_unapproved_head();
    assert_eq!(themes(&f).len(), 1);
    let target = bundle_of(&f, "paper", &approved);

    // As after an upgrade: the record was made by another SeedDesk.
    edit_record(&f, |record| {
        record.repositories.get_mut(&f.name).unwrap().validator = "an earlier SeedDesk".into();
    });

    keep(&f.locations, 2);
    assert_eq!(themes(&f).len(), 1);
    let validator = listed(RepositoryTrust::External, Some(&approved)).validator();
    assert_eq!(
        repo_meta(&f).kept["paper"],
        metadata::KeptTheme {
            commit: approved.clone(),
            validator: validator.clone(),
        }
    );

    // A second pass reads nothing: a damaged file it would refuse goes
    // unnoticed by it, the theme stays and the record is unchanged.
    let shader = target.join("materials/glow.wgsl");
    fs::set_permissions(&shader, fs::Permissions::from_mode(0o600)).unwrap();
    seeddesk_atomic_file::write(&shader, SHADER.replace("0.0", "1.0")).unwrap();
    let before = metadata::read(&f.locations).unwrap();
    keep(&f.locations, 3);
    assert_eq!(themes(&f).len(), 1);
    assert_eq!(metadata::read(&f.locations).unwrap(), before);

    edit_record(&f, |record| {
        record
            .repositories
            .get_mut(&f.name)
            .unwrap()
            .kept
            .get_mut("paper")
            .unwrap()
            .validator = "an earlier SeedDesk".into();
    });
    keep(&f.locations, 4);
    assert!(themes(&f).is_empty());
    assert!(!repo_meta(&f).kept.contains_key("paper"));
}

/// Mocks the desktop appearance service: Query and Apply return Pending until Poll resolves the
/// job, recording applied themes in `applied` on Poll.
fn appearance_showing<'a>(
    theme: &'a str,
    applied: &'a mut Vec<String>,
) -> impl FnMut(
    seeddesk_ui::appearance::service::Operation,
) -> anyhow::Result<seeddesk_ui::appearance::service::Reply>
       + 'a {
    use seeddesk_ui::appearance::service::{Operation, Reply};
    // Each job, by number from 1: the theme an Apply chose, or none.
    let mut jobs: Vec<Option<String>> = Vec::new();
    move |operation| {
        let mut snapshot = seeddesk_ui::appearance::Snapshot::default();
        snapshot.preferences.theme = seeddesk_ui::appearance::theme::ThemeName::new(theme).unwrap();
        match operation {
            Operation::Query => jobs.push(None),
            Operation::Apply { preferences, .. } => {
                jobs.push(Some(preferences.theme.as_str().to_owned()));
            }
            Operation::Poll { job } => {
                let chosen = jobs[usize::try_from(job).unwrap() - 1].take();
                applied.extend(chosen);
                return Ok(Reply::Saved { snapshot });
            }
            Operation::Import { .. } => unreachable!("previews import nothing"),
        }
        Ok(Reply::Pending {
            job: jobs.len() as u64,
        })
    }
}

#[track_caller]
fn edit_record(f: &Fixture, edit: impl FnOnce(&mut metadata::Record)) {
    let held = acquire_install_lock(f);
    let mut record = metadata::read(&f.locations).unwrap();
    edit(&mut record);
    metadata::write(&f.locations, &record, &held).unwrap();
}

/// Fixture installing "chosen" alongside a published preview "previewed" (both with 9 MiB
/// textures); `pass()` runs an install pass on the preview and returns any restored theme.
struct PreviewedRepository {
    f: Fixture,
    commit: String,
    texture: Vec<u8>,
}

impl PreviewedRepository {
    #[track_caller]
    fn new() -> Self {
        let f = fixture();
        with_status(&f);
        let texture = png(16, 16, 9 * 1024 * 1024);
        put_textured(&f, "chosen", &texture);
        let commit = commit(&f);
        keep(&f.locations, 1);
        assert_eq!(themes(&f).len(), 1);
        let this = Self { f, commit, texture };
        this.publish("active", &this.texture);
        this
    }

    fn reference(&self, id: &str) -> String {
        repository::reference(self.f.name.as_str(), id).unwrap()
    }

    fn publish(&self, candidate: &str, texture: &[u8]) {
        let theme = textured_theme("previewed", texture);
        crate::gate::theme_preview::publish_preview_for_tests(
            self.f.locations.home(),
            candidate,
            &self.reference("chosen"),
            vec![(
                RepositoryTheme {
                    request: None,
                    repository: self.f.name.to_string(),
                    id: "previewed".into(),
                    commit: self.commit.clone(),
                    theme: theme.clone(),
                },
                serde_json::to_vec(&theme).unwrap(),
                bundle::Files::from([("textures/backdrop.png".to_owned(), texture.to_vec())]),
            )],
        );
    }

    #[track_caller]
    fn pass(&self, now: u64) -> Vec<String> {
        let held = acquire_install_lock(&self.f);
        let mut applied = Vec::new();
        install(
            &self.f.locations,
            snapshot::read_whole(&self.f.locations).unwrap(),
            &held,
            now,
            &mut || snapshot::read_whole(&self.f.locations),
            &mut appearance_showing(&self.reference("previewed"), &mut applied),
        )
        .unwrap();
        applied
    }

    fn preview_shown(&self) -> bool {
        repository::preview_path(self.f.locations.home()).exists()
    }
}

fn the_ending_is_reported_until_another_preview(repository: &PreviewedRepository, reason: &str) {
    let ended = format!(
        "previewed: The theme preview was ended because the theme no longer fits SeedDesk's \
         limits for its repository: {reason}"
    );
    assert!(
        themes_detail(&repository.f).contains(&ended),
        "{}",
        themes_detail(&repository.f)
    );
    assert!(repository.pass(10).is_empty());
    assert!(
        themes_detail(&repository.f).contains(&ended),
        "a later pass keeps the report: {}",
        themes_detail(&repository.f)
    );
    repository.publish("later", &png(16, 16, 64));
    repository.pass(11);
    assert!(repository.preview_shown());
    assert!(!themes_detail(&repository.f).contains("preview was ended"));
    assert_eq!(
        metadata::read(&repository.f.locations)
            .unwrap()
            .ended_preview,
        None
    );
}

#[test]
fn a_preview_from_a_repository_made_external_is_ended_against_the_new_catalogue() {
    let repository = PreviewedRepository::new();
    assert!(repository.pass(2).is_empty());
    assert!(repository.preview_shown());

    let f = &repository.f;
    assert!(set_external(f, None));
    approve_commit_from_clone(f, &repository.commit, 3);
    assert_eq!(repository.pass(3), ["original"]);
    assert!(themes(f).is_empty());
    assert!(!repository.preview_shown());
    assert_eq!(metadata::read(&f.locations).unwrap().preview, None);
    the_ending_is_reported_until_another_preview(
        &repository,
        "The theme bundle file \"textures/backdrop.png\" holds 9 MiB, more than the 8 MiB a \
         texture in a theme from an external repository may hold.",
    );
}

#[test]
fn a_preview_a_co_developed_repository_no_longer_passes_is_ended_and_reported() {
    let repository = PreviewedRepository::new();
    assert!(repository.pass(2).is_empty());
    let f = &repository.f;
    // As after a SeedDesk whose checks the shown bundle no longer passes:
    // its file differs from what the theme declares, and the check it
    // passed was made by another build.
    let shown = repository::preview_bundle_dir(
        f.locations.home(),
        f.name.as_str(),
        "previewed",
        &repository.commit,
    )
    .join("textures/backdrop.png");
    seeddesk_atomic_file::write(&shown, png(16, 16, 64)).unwrap();
    edit_record(f, |record| {
        for validator in record.preview.as_mut().unwrap().bundles.values_mut() {
            *validator = "an earlier SeedDesk".into();
        }
    });
    assert_eq!(repository.pass(3), [repository.reference("chosen")]);
    assert!(!repository.preview_shown());
    the_ending_is_reported_until_another_preview(
        &repository,
        "The theme bundle file \"textures/backdrop.png\" does not match the SHA-256 the \
         theme declares for it.",
    );
}

#[test]
fn a_preview_is_ended_and_reported_while_the_appearance_service_cannot_answer() {
    let repository = PreviewedRepository::new();
    assert!(repository.pass(2).is_empty());
    let f = &repository.f;
    assert!(set_external(f, None));
    let held = acquire_install_lock(f);
    let listed = snapshot::read_whole(&f.locations).unwrap();
    let mut again = || snapshot::read_whole(&f.locations);
    install(&f.locations, listed, &held, 3, &mut again, &mut |_| {
        Err(anyhow::anyhow!("the desktop is not answering"))
    })
    .unwrap();
    drop(held);
    assert!(!repository.preview_shown());
    assert!(
        themes_detail(f).contains(
            "The theme chosen before it could not be chosen again; choose a theme in Settings."
        ),
        "{}",
        themes_detail(f)
    );
}

#[test]
fn an_ending_is_reported_for_a_repository_the_pass_does_not_reach() {
    let repository = PreviewedRepository::new();
    assert!(repository.pass(2).is_empty());
    let f = &repository.f;
    assert!(set_external(f, None));
    assert_eq!(repository.pass(3), ["original"]);
    let removed = "chosen: The installed theme was removed because it no longer fits \
                   SeedDesk's limits for its repository";
    let ended = "previewed: The theme preview was ended";
    for now in [3, 4] {
        if now == 4 {
            repository.pass(now);
        }
        let detail = themes_detail(f);
        assert!(
            detail.contains(removed) && detail.starts_with(ended),
            "{now}: {detail}"
        );
    }
    // The ending leads the report, so however long the rest grows, bounding
    // it never cuts the ending and the next pass finds it whole to remove.
    let long = std::iter::once(themes_detail(f))
        .chain((0..80).map(|n| format!("other: problem {n} with one of this repository's themes")))
        .collect::<Vec<_>>()
        .join("\n");
    record(&f.locations, &f.name, |status| {
        let status = status.as_mut().expect("the repository's status");
        let message = status.reports["themes"].message.clone();
        let bounded = seeddesk_asset_repositories::bounded_text(&long, 4096);
        status.report("themes", true, &message, Some(bounded.as_str()), 4);
    });
    assert!(themes_detail(f).ends_with('…'));
    repository.publish("later", &png(16, 16, 64));
    repository.pass(5);
    assert!(repository.preview_shown());
    let detail = themes_detail(f);
    assert!(
        detail.contains(removed) && !detail.contains(ended),
        "{detail}"
    );
}

#[test]
fn an_unreadable_kept_bundle_is_not_recorded_as_checked() {
    let (f, approved) = external_with_kept_paper_behind_unapproved_head();
    let older = |record: &mut metadata::Record| {
        record.repositories.get_mut(&f.name).unwrap().validator = "an earlier SeedDesk".into();
    };
    edit_record(&f, older);
    // A declared file is gone: the theme is kept for its presence checks,
    // and not recorded, so every pass looks at it again.
    let shader = bundle_of(&f, "paper", &approved).join("materials/glow.wgsl");
    fs::remove_file(&shader).unwrap();
    for now in [2, 3] {
        keep(&f.locations, now);
        assert_eq!(themes(&f).len(), 1);
        assert!(!repo_meta(&f).kept.contains_key("paper"));
    }
    seeddesk_atomic_file::write(&shader, SHADER).unwrap();
    keep(&f.locations, 4);
    assert!(repo_meta(&f).kept.contains_key("paper"));
}

#[test]
fn a_discovery_to_retry_keeps_what_kept_themes_were_checked_under() {
    let name = RepositoryName::parse("assets").unwrap();
    let kept = BTreeMap::from([(
        "paper".to_owned(),
        metadata::KeptTheme {
            commit: "c".repeat(40),
            validator: "current".into(),
        },
    )]);
    let retried = || Reconciliation {
        attempt: metadata::RepositoryThemes {
            commit: "a".repeat(40),
            validator: "current".into(),
            ..Default::default()
        },
        retry_discovery: true,
    };
    let mut attempts = metadata::Record::default();
    attempts.repositories.insert(
        name.clone(),
        metadata::RepositoryThemes {
            commit: "b".repeat(40),
            validator: "current".into(),
            kept: kept.clone(),
            ..Default::default()
        },
    );
    remember_attempt(&mut attempts, &name, retried());
    assert_eq!(
        attempts.repositories[&name],
        metadata::RepositoryThemes {
            commit: "c".repeat(40),
            kept,
            ..Default::default()
        }
    );
    let mut attempts = metadata::Record::default();
    attempts.repositories.insert(
        name.clone(),
        metadata::RepositoryThemes {
            commit: "b".repeat(40),
            validator: "current".into(),
            ..Default::default()
        },
    );
    remember_attempt(&mut attempts, &name, retried());
    assert!(!attempts.repositories.contains_key(&name));
}

#[test]
fn a_kept_theme_without_a_record_is_recorded_once_checked() {
    let (f, approved) = external_with_kept_paper_behind_unapproved_head();
    fs::remove_file(metadata::record_path(&f.locations)).unwrap();
    keep(&f.locations, 2);
    let record = repo_meta(&f);
    assert_eq!(
        record,
        metadata::RepositoryThemes {
            commit: approved.clone(),
            kept: BTreeMap::from([(
                "paper".to_owned(),
                metadata::KeptTheme {
                    validator: listed(RepositoryTrust::External, Some(&approved)).validator(),
                    commit: approved,
                },
            )]),
            ..Default::default()
        }
    );
    // A record no validator settles: the next time the approved commit is
    // the clone's, the repository is validated afresh.
    assert!(record.validator.is_empty());
    let before = metadata::read(&f.locations).unwrap();
    keep(&f.locations, 3);
    assert_eq!(metadata::read(&f.locations).unwrap(), before);
    assert_eq!(themes(&f).len(), 1);
}
