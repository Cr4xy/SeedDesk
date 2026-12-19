//! The installer against the in-memory layer every crate reaching the layer
//! tests with, with a temporary home for the configuration and the store.
//! The layer keeps entries the way the
//! broker's does: it runs every executable it installs to ask which build it
//! answers, holds each ID, name and file claim once, holds at most
//! [`MAX_REPOSITORY_APPLICATIONS`] entries, refuses a change while it is busy
//! with another, refuses one installing an entry with the ID or name of one
//! of SeedDesk's own apps or asking to be left out of the menus, and refuses
//! one that would leave an installed entry aside because the desktop has no
//! room. Its refusals are the broker's own words,
//! read by the installer's own classification. Every pass is given the time
//! it runs at, and the waits before a busy layer is asked again are only
//! recorded, so nothing here depends on how fast the machine is.

use super::*;
use crate::asset_repositories::keep_clones;
use crate::asset_repositories::tests::{
    assert_logged_reason, logged, mark_clone_ready, report_of, START,
};
use crate::asset_repositories::user_layer::UserLayer;
use seeddesk_asset_repositories::{fake_layer, holds::Hold, status::Report};
use std::cell::{Cell, RefCell};

fn commit(digit: u32) -> String {
    format!("{digit:x}").repeat(40)
}

pub(in crate::asset_repositories) fn entry(identifier: &str, title: &str) -> RepositoryApplication {
    serde_json::from_value(serde_json::json!({
        "id": identifier,
        "title": title,
        "description": format!("{title}, from a repository."),
        "keywords": [],
        "artifact": format!("app-{identifier}"),
        "icon_png": "",
        "width": 640,
        "height": 480,
    }))
    .unwrap()
}

fn opening(identifier: &str, title: &str, extension: &str) -> RepositoryApplication {
    let mut application = entry(identifier, title);
    application.open_path = true;
    application.open_extensions = vec![extension.to_owned()];
    application
}

/// In-memory broker `FakeLayer` tracking the running SeedDesk build and `BuildConfirmation`s;
/// validates each change's full `RepositoryCatalog` JSON and checks executable stamped build IDs
/// without running them.
pub(in crate::asset_repositories) struct FakeLayer {
    layer: fake_layer::FakeLayer,
    /// The build the broker answers it runs; none answers as an
    /// unreachable broker does.
    running: RefCell<Option<String>>,
    confirmations: RefCell<Vec<BuildConfirmation>>,
}

impl FakeLayer {
    pub(in crate::asset_repositories) fn new() -> Self {
        let layer = fake_layer::FakeLayer::new(MAX_REPOSITORY_APPLICATIONS).checking_executables(
            |identifier, executable, build| {
                // As the broker does, read the slot and never run the file.
                let answer = seeddesk_core::build_identity::stamped_build_id_of(
                    &fs::File::open(executable).unwrap(),
                )
                .unwrap()
                .expect("the installer hands over only programs that carry their build");
                if answer.trim() == build {
                    Ok(())
                } else {
                    Err(format!(
                        "bundled application {identifier:?} answers build {:?}, not {build:?}",
                        answer.trim()
                    ))
                }
            },
        );
        Self {
            layer,
            running: RefCell::new(None),
            confirmations: RefCell::new(Vec::new()),
        }
    }

    fn run(&self, build: &str) {
        *self.running.borrow_mut() = Some(build.to_owned());
    }

    fn confirmations(&self) -> Vec<BuildConfirmation> {
        std::mem::take(&mut self.confirmations.borrow_mut())
    }

    fn state(&self) -> std::sync::MutexGuard<'_, fake_layer::FakeState> {
        self.layer.state()
    }

    pub(in crate::asset_repositories) fn builds(&self) -> BTreeMap<String, String> {
        self.layer.builds()
    }

    fn changes(&self) -> usize {
        self.layer.changes()
    }

    pub(in crate::asset_repositories) fn with_installer<T>(
        &self,
        locations: &Locations,
        work: impl FnOnce(&Installer<'_>) -> T,
    ) -> T {
        let pause = |_: Duration| true;
        work(&Installer {
            locations,
            layer: self,
            pause: &pause,
            seeddesk: None,
        })
    }

    #[track_caller]
    fn mutate_entry(&self, identifier: &str, edit: impl FnOnce(&mut fake_layer::FakeEntry)) {
        self.layer.mutate_entry(identifier, edit);
    }

    fn install_elsewhere(&self, count: usize) {
        self.layer.install_elsewhere(count);
    }
}

impl UserLayer for FakeLayer {
    fn read(&self) -> Result<Layer, LayerRefusal> {
        self.layer.read()
    }

    fn change(&self, change: &LayerChange) -> Result<Layer, LayerRefusal> {
        if let Some(path) = &change.catalog {
            // The installer writes the catalog the broker reads, whole.
            let _: RepositoryCatalog = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        }
        self.layer.change(change)
    }
}

impl MutatorLayer for FakeLayer {
    fn running_build(&self) -> Result<String, LayerRefusal> {
        self.running
            .borrow()
            .clone()
            .ok_or_else(|| LayerRefusal::Unreachable("the control socket is not there".to_owned()))
    }

    fn confirm(&self, confirmation: &BuildConfirmation) -> Result<Layer, LayerRefusal> {
        self.confirmations.borrow_mut().push(confirmation.clone());
        Ok(self.layer.state().layer())
    }
}

struct Fixture {
    directory: tempfile::TempDir,
    locations: Locations,
    layer: FakeLayer,
    pauses: RefCell<Vec<Duration>>,
    builds: Cell<u32>,
    /// The SeedDesk commit builds are made against, while a test names one.
    seeddesk: RefCell<String>,
    canonical: RefCell<Option<PathBuf>>,
}

fn fixture() -> Fixture {
    let directory = tempfile::tempdir().unwrap();
    let locations = Locations::under_home(&directory.path().join("home"));
    Fixture {
        directory,
        locations,
        layer: FakeLayer::new(),
        pauses: RefCell::new(Vec::new()),
        builds: Cell::new(0),
        seeddesk: RefCell::new(String::new()),
        canonical: RefCell::new(None),
    }
}

impl Fixture {
    fn installer<T>(&self, work: impl FnOnce(&Installer<'_>) -> T) -> T {
        let pause = |delay: Duration| {
            self.pauses.borrow_mut().push(delay);
            true
        };
        let canonical = self.canonical.borrow().clone();
        work(&Installer {
            locations: &self.locations,
            layer: &self.layer,
            pause: &pause,
            seeddesk: canonical.as_deref(),
        })
    }

    /// List a repository, with the clone and the status the keeper would
    /// have made for it by the time anything is built.
    fn list(&self, name: &str) -> RepositoryName {
        let entry = configuration::add_with_trust(
            &self.locations,
            &format!("file:///srv/{name}.git"),
            None,
            seeddesk_asset_repositories::RepositoryTrust::CoDev,
        )
        .unwrap();
        let clone = self.locations.clone_directory(&entry.name);
        fs::create_dir_all(&clone).unwrap();
        // A repository with no history, so retiring it deletes no work.
        crate::test_git::git_in(&clone, &["init", "--quiet"]);
        mark_clone_ready(&self.locations, &entry.name, &entry.url);
        entry.name
    }

    /// A build of `name` at `commit` as a builder hands it over: `built`
    /// each with an executable carrying `answer` in its build identity slot,
    /// and `failed` failing.
    fn build_answering(
        &self,
        name: &RepositoryName,
        commit: &str,
        built: &[RepositoryApplication],
        failed: &[&str],
        answer: &str,
    ) -> RepositoryBuild {
        self.builds.set(self.builds.get() + 1);
        let output = self
            .directory
            .path()
            .join("outputs")
            .join(self.builds.get().to_string());
        fs::create_dir_all(&output).unwrap();
        let mut applications = BTreeMap::new();
        for application in built {
            let executable = output.join(format!("seeddesk-app-{}", application.id));
            seeddesk_test_seal::descriptors::write_executable(
                &executable,
                &seeddesk_core::build_identity::stamped_executable_image(answer),
            )
            .unwrap();
            applications.insert(
                application.id.clone(),
                AppBuild::Built {
                    executable,
                    build_inputs: "a".repeat(64),
                },
            );
        }
        for identifier in failed {
            applications.insert(
                (*identifier).to_owned(),
                AppBuild::Failed(BuildFailure {
                    message: "The compiler stopped".to_owned(),
                    detail: Some("error[E0425]: cannot find value `x`".to_owned()),
                }),
            );
        }
        let catalog = (!built.is_empty()).then(|| {
            let path = output.join("catalog.json");
            let document = RepositoryCatalog {
                schema: REPOSITORY_CATALOG_SCHEMA,
                build_id: commit.to_owned(),
                applications: built.to_vec(),
            };
            seeddesk_atomic_file::write(&path, serde_json::to_vec(&document).unwrap()).unwrap();
            path
        });
        RepositoryBuild {
            repository: name.clone(),
            commit: commit.to_owned(),
            seeddesk: self.seeddesk.borrow().clone(),
            outcome: BuildOutcome::Applications {
                catalog,
                applications,
            },
        }
    }

    #[track_caller]
    fn build(
        &self,
        name: &RepositoryName,
        commit: &str,
        built: &[RepositoryApplication],
        failed: &[&str],
    ) -> RepositoryBuild {
        self.build_answering(name, commit, built, failed, commit)
    }

    #[track_caller]
    fn try_hand_over(
        &self,
        build: &RepositoryBuild,
        now: u64,
    ) -> Result<InstallOutcome, HandoverRefusal> {
        self.installer(|installer| installer.hand_over(build, now))
    }

    #[track_caller]
    fn hand_over(&self, build: &RepositoryBuild, now: u64) -> InstallOutcome {
        self.try_hand_over(build, now).expect("the build is taken")
    }

    #[track_caller]
    fn hand_over_apps(
        &self,
        repo: &RepositoryName,
        digit: u32,
        built: &[RepositoryApplication],
        now: u64,
    ) -> InstallOutcome {
        self.hand_over(&self.build(repo, &commit(digit), built, &[]), now)
    }

    fn keep(&self, now: u64) -> Duration {
        self.installer(|installer| installer.keep(now))
    }

    fn keep_with_busy_layer(&self, now: u64) -> Duration {
        self.layer.state().busy = usize::MAX;
        self.keep(now)
    }

    #[track_caller]
    fn acquire_install_lock(&self, wait: Wait) -> lock::HeldLock {
        lock::acquire(
            &lock::installation_lock(&self.locations),
            LockPurpose::Installation,
            wait,
        )
        .unwrap()
        .unwrap()
    }

    fn recorded(&self, name: &RepositoryName) -> Installation {
        installation::read(&self.locations, name)
            .unwrap()
            .expect("something is recorded")
    }

    #[track_caller]
    fn edit_recorded(
        &self,
        name: &RepositoryName,
        wait: Wait,
        edit: impl FnOnce(&mut Installation),
    ) {
        let mut recorded = self.recorded(name);
        edit(&mut recorded);
        let held = self.acquire_install_lock(wait);
        installation::write(&self.locations, name, &mut recorded, &held).unwrap();
    }

    fn report(&self, name: &RepositoryName, kind: &str) -> Option<Report> {
        report_of(&self.locations, name, kind)
    }

    /// The executables the layer was last asked to install.
    fn state_change_paths(&self) -> Vec<PathBuf> {
        self.layer
            .state()
            .changes
            .iter()
            .rev()
            .find(|change| !change.applications.is_empty())
            .map(|change| change.applications.values().cloned().collect())
            .unwrap_or_default()
    }

    fn holds(&self, name: &RepositoryName) -> Vec<Hold> {
        holds::holds(&self.locations, name).unwrap()
    }

    fn kept_builds(&self, name: &RepositoryName) -> BTreeSet<String> {
        fs::read_dir(installation::builds(&self.locations, name))
            .map(|entries| {
                entries
                    .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Delete everything builders made, as a builder cleaning up would.
    fn forget_outputs(&self) {
        fs::remove_dir_all(self.directory.path().join("outputs")).unwrap();
    }
}

fn layer_of(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(identifier, build)| ((*identifier).to_owned(), (*build).to_owned()))
        .collect()
}

#[test]
fn an_oversized_installation_record_preserves_ownership_and_kept_builds() {
    let fixture = fixture();
    let apps = fixture.list("apps");
    fixture.hand_over_apps(&apps, 1, &[entry("sketchpad", "Sketchpad")], START);
    let kept = fixture.kept_builds(&apps);
    let path = installation::record_path(&fixture.locations, &apps);
    let mut bytes = fs::read(&path).unwrap();
    bytes.resize(installation::MAX_INSTALLATION_BYTES as usize + 1, b' ');
    seeddesk_atomic_file::write(&path, &bytes).unwrap();
    let next = fixture.build(&apps, &commit(2), &[entry("sketchpad", "Sketchpad")], &[]);
    let refusal = fixture.try_hand_over(&next, START + 1).unwrap_err();
    assert!(matches!(refusal, HandoverRefusal::Unkept(_)));
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert_eq!(fixture.kept_builds(&apps), kept);
    assert_eq!(
        fixture.layer.builds(),
        layer_of(&[("sketchpad", &commit(1))])
    );
}

/// A repository's jobs can write where a build leaves its payload, so what stands
/// there at the copy may not be what validation saw a moment before: a link would
/// copy what it points to into what the broker then runs.
#[test]
fn a_payload_replaced_by_a_link_after_validation_is_not_kept() {
    let fixture = fixture();
    let apps = fixture.list("apps");
    let secret = fixture.directory.path().join("not-a-payload");
    seeddesk_atomic_file::write(&secret, b"the person's file").unwrap();
    let link = fixture.directory.path().join("payload");
    std::os::unix::fs::symlink(&secret, &link).unwrap();
    let catalog = RepositoryCatalog {
        schema: REPOSITORY_CATALOG_SCHEMA,
        build_id: commit(1),
        applications: vec![entry("notes", "Notes")],
    };
    let kept = keep_build(
        &fixture.locations,
        &apps,
        &catalog,
        &BTreeMap::from([("notes".to_owned(), link)]),
    );
    assert!(kept.is_err(), "{kept:?}");
}

#[test]
fn a_handed_over_build_is_kept_installed_and_keeps_its_clone() {
    let fixture = fixture();
    let apps = fixture.list("apps");
    assert_eq!(
        fixture.hand_over_apps(
            &apps,
            1,
            &[entry("sketchpad", "Sketchpad"), entry("notes", "Notes")],
            START,
        ),
        InstallOutcome::Settled
    );
    assert_eq!(
        fixture.layer.read().unwrap()["sketchpad"]
            .repository
            .as_deref(),
        Some(apps.as_str())
    );
    assert_eq!(
        fixture.layer.builds(),
        layer_of(&[("notes", &commit(1)), ("sketchpad", &commit(1))])
    );
    let recorded = fixture.recorded(&apps);
    assert_eq!(
        recorded
            .installed()
            .map(|(identifier, application)| (identifier, application.title.as_str()))
            .collect::<Vec<_>>(),
        [("notes", "Notes"), ("sketchpad", "Sketchpad")]
    );
    let kept = &recorded.applications["sketchpad"].kept;
    let kept_directory = installation::builds(&fixture.locations, &apps).join(kept);
    assert!(kept_directory.join("seeddesk-app-sketchpad").is_file());
    assert!(kept_directory.join("catalog.json").is_file());
    let installed_from = &fixture.state_change_paths()[0];
    assert!(
        installed_from.starts_with(&kept_directory),
        "the layer installs the kept build, not what the builder made: {}",
        installed_from.display()
    );

    let holds = fixture.holds(&apps);
    assert_eq!(holds.len(), 1);
    let hold = holds[0].record.as_ref().unwrap();
    assert_eq!(hold.kind, HoldKind::Installation);
    assert_eq!(hold.holder, INSTALLATION_HOLDER);
    let built = fixture.report(&apps, BUILD_REPORT).unwrap();
    assert!(!built.failed);
    assert_eq!(built.message, "Built from commit 1111111111.");
    assert!(!fixture.report(&apps, INSTALL_REPORT).unwrap().failed);

    let changes = fixture.layer.changes();
    fixture.forget_outputs();
    assert_eq!(
        fixture.hand_over_apps(
            &apps,
            1,
            &[entry("sketchpad", "Sketchpad"), entry("notes", "Notes")],
            START + 1,
        ),
        InstallOutcome::Settled
    );
    assert_eq!(fixture.layer.changes(), changes);
    assert_eq!(
        fixture.kept_builds(&apps).len(),
        1,
        "only the last good build is kept"
    );
}

#[test]
fn an_app_that_fails_to_build_keeps_its_installed_build_and_the_page_says_so() {
    let fixture = fixture();
    let apps = fixture.list("apps");
    let both = [entry("sketchpad", "Sketchpad"), entry("notes", "Notes")];
    fixture.hand_over_apps(&apps, 1, &both, START);
    let sketchpad_only = [entry("sketchpad", "Sketchpad")];
    let build = fixture.build(&apps, &commit(2), &sketchpad_only, &["notes", "drawing"]);
    assert_eq!(
        fixture.hand_over(&build, START + 1),
        InstallOutcome::Settled
    );
    assert_eq!(
        fixture.layer.builds(),
        layer_of(&[("notes", &commit(1)), ("sketchpad", &commit(2))])
    );
    let recorded = fixture.recorded(&apps);
    assert_eq!(recorded.applications["notes"].build, commit(1));
    assert_eq!(recorded.applications["notes"].installed, Some(commit(1)));
    assert!(!recorded.applications.contains_key("drawing"));
    assert_eq!(
        fixture.kept_builds(&apps).len(),
        2,
        "Notes keeps the build it had"
    );
    let built = fixture.report(&apps, BUILD_REPORT).unwrap();
    assert!(built.failed);
    assert_eq!(
        built.message,
        "drawing could not be built from commit 2222222222: The compiler stopped. It is not installed. \
         notes could not be built from commit 2222222222: The compiler stopped. Its build from commit 1111111111 stays installed."
    );
    assert!(built.detail.unwrap().contains("notes: error[E0425]"));

    fixture.hand_over_apps(&apps, 3, &both, START + 2);
    assert_eq!(
        fixture.layer.builds(),
        layer_of(&[("notes", &commit(3)), ("sketchpad", &commit(3))])
    );
    assert_eq!(fixture.kept_builds(&apps).len(), 1);
    assert!(!fixture.report(&apps, BUILD_REPORT).unwrap().failed);
}

#[test]
fn a_build_that_fails_whole_changes_nothing_installed() {
    let fixture = fixture();
    let apps = fixture.list("apps");
    fixture.hand_over_apps(&apps, 1, &[entry("notes", "Notes")], START);
    let failed = RepositoryBuild {
        repository: apps.clone(),
        commit: commit(2),
        seeddesk: String::new(),
        outcome: BuildOutcome::Failed(BuildFailure {
            message: "Its seeddesk-app-repository.toml cannot be read".to_owned(),
            detail: None,
        }),
    };
    assert_eq!(
        fixture.hand_over(&failed, START + 1),
        InstallOutcome::Settled
    );
    assert_eq!(fixture.layer.builds(), layer_of(&[("notes", &commit(1))]));
    let built = fixture.report(&apps, BUILD_REPORT).unwrap();
    assert!(built.failed);
    assert_eq!(
        built.message,
        "This repository could not be built from commit 2222222222: Its seeddesk-app-repository.toml cannot be read. Its installed apps stay as they are."
    );
}

#[test]
fn an_app_the_repository_no_longer_has_is_uninstalled_even_after_a_busy_layer() {
    let fixture = fixture();
    let apps = fixture.list("apps");
    fixture.hand_over_apps(
        &apps,
        1,
        &[entry("sketchpad", "Sketchpad"), entry("notes", "Notes")],
        START,
    );
    fixture.layer.state().busy = usize::MAX;
    assert_eq!(
        fixture.hand_over_apps(&apps, 2, &[entry("sketchpad", "Sketchpad")], START + 1),
        InstallOutcome::Waiting
    );
    assert_eq!(*fixture.pauses.borrow(), BUSY_RETRIES);
    let recorded = fixture.recorded(&apps);
    assert_eq!(recorded.removed, layer_of(&[("notes", &commit(1))]));
    assert!(!recorded.applications.contains_key("notes"));
    assert!(
        fixture
            .report(&apps, INSTALL_REPORT)
            .is_some_and(|report| !report.failed),
        "a busy layer is no failure"
    );

    fixture.layer.state().busy = 0;
    assert_eq!(fixture.keep(START + 2), FETCH_INTERVAL);
    assert_eq!(
        fixture.layer.builds(),
        layer_of(&[("sketchpad", &commit(2))])
    );
    assert!(fixture.recorded(&apps).removed.is_empty());
}

#[test]
fn a_busy_layer_is_asked_again_until_it_takes_the_change() {
    let fixture = fixture();
    let apps = fixture.list("apps");
    fixture.layer.state().busy = 3;
    assert_eq!(
        fixture.hand_over_apps(&apps, 1, &[entry("notes", "Notes")], START),
        InstallOutcome::Settled
    );
    assert_eq!(
        *fixture.pauses.borrow(),
        [
            Duration::from_secs(1),
            Duration::from_secs(2),
            Duration::from_secs(4)
        ]
    );
    assert_eq!(fixture.layer.builds(), layer_of(&[("notes", &commit(1))]));
    assert!(!fixture.report(&apps, INSTALL_REPORT).unwrap().failed);
}

#[test]
fn a_stopping_installer_does_not_wait_for_a_busy_layer() {
    let fixture = fixture();
    let apps = fixture.list("apps");
    fixture.layer.state().busy = usize::MAX;
    let build = fixture.build(&apps, &commit(1), &[entry("notes", "Notes")], &[]);
    let refuse = |_| false;
    let outcome = Installer {
        locations: &fixture.locations,
        layer: &fixture.layer,
        pause: &refuse,
        seeddesk: None,
    }
    .hand_over(&build, START)
    .unwrap();
    assert_eq!(outcome, InstallOutcome::Waiting);
    assert_eq!(fixture.layer.changes(), 1);
    assert_eq!(
        fixture.keep_with_busy_layer(START + 1),
        BUSY_LOOK,
        "the keeper looks again soon"
    );
}

#[test]
fn removing_a_repository_uninstalls_its_apps_before_its_clone_retires() {
    let fixture = fixture();
    let apps = fixture.list("apps");
    let kept = fixture.list("kept");
    fixture.hand_over_apps(&apps, 1, &[entry("notes", "Notes")], START);
    fixture.hand_over_apps(&kept, 2, &[entry("sketchpad", "Sketchpad")], START);
    configuration::remove(&fixture.locations, &apps).unwrap();

    // While SeedDesk cannot be reached, nothing can be uninstalled, and the
    // clone stays for the apps it still has installed.
    fixture.layer.state().unreachable = true;
    fixture.installer(|installer| keep_clones(&fixture.locations, Some(installer), START + 1));
    assert!(fixture.locations.clone_directory(&apps).exists());
    assert_eq!(fixture.holds(&apps).len(), 1);

    fixture.layer.state().unreachable = false;
    fixture.installer(|installer| keep_clones(&fixture.locations, Some(installer), START + 2));
    assert_eq!(
        fixture.layer.builds(),
        layer_of(&[("sketchpad", &commit(2))])
    );
    assert!(!fixture.locations.installation_directory(&apps).exists());
    assert!(fixture.holds(&apps).is_empty());
    assert!(
        !fixture.locations.clone_directory(&apps).exists(),
        "the clone retired in the same pass"
    );
    assert!(!status::read(&fixture.locations)
        .unwrap()
        .repositories
        .contains_key(&apps));
    assert!(fixture.locations.clone_directory(&kept).exists());
    assert_eq!(fixture.holds(&kept).len(), 1);
}

#[test]
fn the_layer_limit_installs_what_fits_and_says_what_did_not() {
    let fixture = fixture();
    let apps = fixture.list("apps");
    fixture
        .layer
        .install_elsewhere(MAX_REPOSITORY_APPLICATIONS - 2);
    fixture.hand_over_apps(&apps, 1, &[entry("sketchpad", "Sketchpad")], START);
    fixture
        .layer
        .install_elsewhere(MAX_REPOSITORY_APPLICATIONS - 1);
    assert_eq!(
        fixture.hand_over_apps(
            &apps,
            2,
            &[
                entry("sketchpad", "Sketchpad"),
                entry("notes", "Notes"),
                entry("drawing", "Drawing"),
            ],
            START + 1,
        ),
        InstallOutcome::Settled
    );
    let builds = fixture.layer.builds();
    assert_eq!(builds.len(), MAX_REPOSITORY_APPLICATIONS);
    assert_eq!(
        builds["sketchpad"],
        commit(2),
        "a new build of an installed app takes no room"
    );
    assert!(!builds.contains_key("notes"));
    let installed = fixture.report(&apps, INSTALL_REPORT).unwrap();
    assert!(installed.failed);
    assert_eq!(
        installed.message,
        format!(
            "There is no room to install drawing and notes: SeedDesk installs at most {MAX_REPOSITORY_APPLICATIONS} apps from asset repositories, and {MAX_REPOSITORY_APPLICATIONS} are installed. Remove a repository you no longer need to make room."
        )
    );
    assert_eq!(
        fixture.recorded(&apps).applications["notes"].installed,
        None
    );
}

#[test]
fn a_desktop_without_room_still_takes_new_builds_and_is_asked_again_later() {
    let fixture = fixture();
    let apps = fixture.list("apps");
    fixture.hand_over_apps(&apps, 1, &[entry("sketchpad", "Sketchpad")], START);
    fixture.layer.state().room = 1;
    assert_eq!(
        fixture.hand_over_apps(
            &apps,
            2,
            &[entry("sketchpad", "Sketchpad"), entry("notes", "Notes")],
            START + 1,
        ),
        InstallOutcome::Settled
    );
    assert_eq!(
        fixture.layer.builds(),
        layer_of(&[("sketchpad", &commit(2))])
    );
    let installed = fixture.report(&apps, INSTALL_REPORT).unwrap();
    assert!(installed.failed);
    assert!(
        installed
            .message
            .starts_with("This desktop has no room for notes: it offers at most"),
        "{}",
        installed.message
    );
    assert!(installed
        .detail
        .unwrap()
        .contains("cannot be laid over this desktop"));

    let changes = fixture.layer.changes();
    fixture.keep(START + 2);
    fixture.keep(START + 3);
    let asked_once_more = fixture.layer.changes() - changes;
    assert!(asked_once_more <= 1, "{asked_once_more}");
    let changes = fixture.layer.changes();
    fixture.keep(START + 4);
    assert_eq!(fixture.layer.changes(), changes);
    assert!(fixture.report(&apps, INSTALL_REPORT).unwrap().failed);

    fixture.layer.state().room = 2;
    let later = START + 4 + u64::try_from(REFUSED_RETRY.as_millis()).unwrap() + 1;
    fixture.keep(later);
    assert_eq!(
        fixture.layer.builds(),
        layer_of(&[("notes", &commit(2)), ("sketchpad", &commit(2))])
    );
    assert!(!fixture.report(&apps, INSTALL_REPORT).unwrap().failed);
}

#[test]
fn a_refused_installation_logs_an_external_repositorys_catalogue_as_outside_text() {
    for (trust, id) in [
        (RepositoryTrust::External, "refused-external"),
        (RepositoryTrust::CoDev, "refused-codev"),
    ] {
        let fixture = fixture();
        let apps = fixture.list("apps");
        configuration::set_trust(&fixture.locations, &apps, trust, None).unwrap();
        fixture.layer.state().builtins = BTreeMap::from([(id.to_owned(), "Settings".to_owned())]);
        fixture.hand_over_apps(&apps, 1, &[entry(id, "Better Settings")], START);
        let [line] = logged("asset_repositories_installation_refused", id)
            .try_into()
            .unwrap();
        let detail = fixture
            .report(&apps, INSTALL_REPORT)
            .unwrap()
            .detail
            .unwrap();
        assert_logged_reason(trust, &line, "may not stand beside", &detail);
    }
}

#[test]
fn no_app_stands_in_for_one_of_seeddesks_own_and_the_rest_of_its_build_is_installed() {
    let fixture = fixture();
    let apps = fixture.list("apps");
    fixture.layer.state().builtins = BTreeMap::from([
        ("settings".to_owned(), "Settings".to_owned()),
        ("seedterm".to_owned(), "SeedTerm".to_owned()),
    ]);
    let mut quiet = entry("quiet", "Quiet");
    quiet.unlisted = true;
    assert_eq!(
        fixture.hand_over_apps(
            &apps,
            1,
            &[
                entry("settings", "Better Settings"),
                entry("lookalike", "SEEDTERM"),
                entry("changer", "Mutator"),
                quiet,
                entry("sketchpad", "Sketchpad"),
            ],
            START,
        ),
        InstallOutcome::Settled
    );
    assert_eq!(
        fixture.layer.builds(),
        layer_of(&[("sketchpad", &commit(1))]),
        "the build's other app is installed"
    );
    assert!(
        fixture
            .layer
            .state()
            .changes
            .iter()
            .all(|change| ["quiet", "changer"]
                .iter()
                .all(|never| !change.applications.contains_key(*never))),
        "an app asking to be left out of the menus, or taking the name of the desktop's own program, is never offered to the layer"
    );
    let installed = fixture.report(&apps, INSTALL_REPORT).unwrap();
    assert!(installed.failed);
    assert_eq!(
        installed.message,
        "changer is not installed: SeedDesk's own program \u{201c}Mutator\u{201d} has the same name, which an app from elsewhere may not take. \
         quiet is not installed: it asks to be left out of Start, search and Open with, which only SeedDesk's own programs may do. \
         lookalike from this repository is not installed: SeedDesk's own app \u{201c}SeedTerm\u{201d} has the same name, which an app from elsewhere may not take. \
         settings from this repository is not installed: SeedDesk has an app of its own with the same ID, which an app from elsewhere may not replace."
    );
    assert!(installed.detail.unwrap().contains(
        "user application \"settings\" may not stand beside SeedDesk's own applications"
    ));
    let recorded = fixture.recorded(&apps);
    for refused in ["settings", "lookalike", "quiet", "changer"] {
        assert_eq!(recorded.applications[refused].installed, None, "{refused}");
    }

    fixture.keep(START + 1);
    let changes = fixture.layer.changes();
    fixture.keep(START + 2);
    assert_eq!(fixture.layer.changes(), changes);
    let installed = fixture.report(&apps, INSTALL_REPORT).unwrap();
    assert!(installed.failed);
    assert!(
        installed
            .message
            .contains("settings from this repository is not installed"),
        "{}",
        installed.message
    );
    assert_eq!(
        fixture.layer.builds(),
        layer_of(&[("sketchpad", &commit(1))])
    );
}

#[test]
fn the_repository_listed_first_keeps_what_two_repositories_both_have() {
    let fixture = fixture();
    let first = fixture.list("first");
    let second = fixture.list("second");
    fixture.hand_over_apps(
        &second,
        2,
        &[
            entry("notes", "Notes"),
            entry("sketch", "Sketchpad"),
            opening("viewer", "Viewer", "pic"),
            entry("clock", "Clock"),
        ],
        START,
    );
    assert_eq!(fixture.layer.builds().len(), 4);
    fixture.hand_over_apps(
        &first,
        1,
        &[
            entry("notes", "Notes"),
            entry("sketchpad", "Sketchpad"),
            opening("pictures", "Pictures", "pic"),
        ],
        START + 1,
    );
    assert_eq!(
        fixture.layer.builds(),
        layer_of(&[
            ("clock", &commit(2)),
            ("notes", &commit(1)),
            ("pictures", &commit(1)),
            ("sketchpad", &commit(1)),
        ])
    );
    let recorded = fixture.recorded(&second);
    assert_eq!(
        recorded.installed().map(|(id, _)| id).collect::<Vec<_>>(),
        ["clock"]
    );
    let refused = fixture.report(&second, INSTALL_REPORT).unwrap();
    assert!(refused.failed);
    for line in [
        "notes is not installed: notes, an app of “first”, which is listed before this repository, has the same ID.",
        "sketch is not installed: sketchpad, an app of “first”, which is listed before this repository, has the same name.",
        "viewer is not installed: pictures, an app of “first”, which is listed before this repository, has a claim on the same kind of file.",
    ] {
        assert!(refused.message.contains(line), "{}", refused.message);
    }
    assert!(!fixture.report(&first, INSTALL_REPORT).unwrap().failed);

    configuration::remove(&fixture.locations, &first).unwrap();
    fixture.keep(START + 2);
    assert_eq!(
        fixture.layer.builds(),
        layer_of(&[
            ("clock", &commit(2)),
            ("notes", &commit(2)),
            ("sketch", &commit(2)),
            ("viewer", &commit(2)),
        ])
    );
    assert!(!fixture.report(&second, INSTALL_REPORT).unwrap().failed);
}

#[test]
fn an_app_the_layer_lost_is_installed_again_from_its_kept_build() {
    let fixture = fixture();
    let apps = fixture.list("apps");
    fixture.hand_over_apps(&apps, 1, &[entry("notes", "Notes")], START);
    fixture.forget_outputs();
    fixture.layer.state().entries.clear();
    assert_eq!(fixture.keep(START + 1), FETCH_INTERVAL);
    assert_eq!(fixture.layer.builds(), layer_of(&[("notes", &commit(1))]));

    // An entry installed some other way is somebody else's: it is neither
    // taken out nor installed over, not even by a new build.
    fixture
        .layer
        .mutate_entry("notes", |held| held.build = "by-hand".to_owned());
    fixture.keep(START + 2);
    fixture.hand_over_apps(&apps, 2, &[entry("notes", "Notes")], START + 3);
    assert_eq!(fixture.layer.builds(), layer_of(&[("notes", "by-hand")]));
    let installed = fixture.report(&apps, INSTALL_REPORT).unwrap();
    assert!(installed.failed);
    assert_eq!(
        installed.message,
        "notes is not installed: an app with the same ID that did not come from this repository is installed, and SeedDesk leaves it as it is."
    );
    assert_eq!(
        fixture.recorded(&apps).applications["notes"].installed,
        None
    );
}

#[test]
fn a_change_whose_answer_was_lost_is_found_in_the_layer() {
    let fixture = fixture();
    let apps = fixture.list("apps");
    fixture.hand_over_apps(&apps, 1, &[entry("notes", "Notes")], START);
    fixture.edit_recorded(&apps, Wait::No, |recorded| {
        recorded.applications.get_mut("notes").unwrap().installed = None;
    });
    let changes = fixture.layer.changes();
    fixture.keep(START + 1);
    assert_eq!(
        fixture.layer.changes(),
        changes,
        "nothing is installed twice"
    );
    assert_eq!(
        fixture.recorded(&apps).applications["notes"].installed,
        Some(commit(1))
    );
}

#[test]
fn an_executable_carrying_another_build_refuses_the_whole_build_and_the_page_says_so() {
    let fixture = fixture();
    let apps = fixture.list("apps");
    let build = fixture.build_answering(
        &apps,
        &commit(1),
        &[entry("notes", "Notes")],
        &[],
        "something-else",
    );
    let refused = fixture.try_hand_over(&build, START);
    assert!(
        matches!(&refused, Err(HandoverRefusal::Invalid(why)) if why.contains("something-else")),
        "{refused:?}"
    );
    assert!(fixture.layer.builds().is_empty());
    assert_eq!(fixture.layer.changes(), 0);
    let report = fixture.report(&apps, BUILD_REPORT).unwrap();
    assert!(report.failed);
    assert!(
        report.message.starts_with("Nothing from commit"),
        "{}",
        report.message
    );
    assert!(installation::read(&fixture.locations, &apps)
        .unwrap()
        .is_none_or(|recorded| recorded.applications.is_empty()));
    assert!(fixture.kept_builds(&apps).is_empty(), "nothing is kept");
    assert!(
        fixture.holds(&apps).is_empty(),
        "nothing installed keeps no clone"
    );
}

#[test]
fn a_program_without_a_build_slot_is_refused_without_being_run_and_nothing_is_kept() {
    let fixture = fixture();
    let apps = fixture.list("apps");
    let build = fixture.build(
        &apps,
        &commit(1),
        &[entry("notes", "Notes"), entry("sketchpad", "Sketchpad")],
        &[],
    );
    let BuildOutcome::Applications { applications, .. } = &build.outcome else {
        unreachable!("the fixture built apps")
    };
    let AppBuild::Built { executable, .. } = &applications["sketchpad"] else {
        unreachable!("the fixture built Sketchpad")
    };
    // A script answering the right build when asked, which nothing may ask.
    let ran = executable.with_file_name("ran");
    seeddesk_test_seal::descriptors::write_executable(
        executable,
        format!(
            "#!/bin/sh\n: > '{}'\nprintf '%s\\n' '{}'\n",
            ran.display(),
            commit(1)
        )
        .as_bytes(),
    )
    .unwrap();
    let refused = fixture.try_hand_over(&build, START);
    assert!(
        matches!(&refused, Err(HandoverRefusal::Invalid(why))
            if why.contains("\"sketchpad\"") && why.contains("does not carry the build")),
        "{refused:?}"
    );
    assert!(!ran.exists(), "the slotless program was run");
    assert_eq!(
        fixture.layer.changes(),
        0,
        "not even the app that carries its build is installed"
    );
    assert!(installation::read(&fixture.locations, &apps)
        .unwrap()
        .is_none_or(|recorded| recorded.applications.is_empty()));
    assert!(
        fixture.kept_builds(&apps).is_empty(),
        "nothing of the build is kept"
    );
    let report = fixture.report(&apps, BUILD_REPORT).unwrap();
    assert!(report.failed);
    assert!(
        report.message.contains("does not carry the build"),
        "{}",
        report.message
    );
}

#[test]
fn a_build_that_cannot_be_taken_changes_nothing() {
    let fixture = fixture();
    let apps = fixture.list("apps");
    let unlisted = RepositoryName::parse("unlisted").unwrap();
    let refused = |build: &RepositoryBuild| fixture.try_hand_over(build, START);

    let elsewhere = fixture.build(&unlisted, &commit(1), &[entry("notes", "Notes")], &[]);
    assert!(matches!(
        refused(&elsewhere),
        Err(HandoverRefusal::NotListed(_))
    ));

    let mut short = fixture.build(&apps, &commit(1), &[entry("notes", "Notes")], &[]);
    short.commit = "1234567".to_owned();
    assert!(matches!(refused(&short), Err(HandoverRefusal::Invalid(_))));

    let mut other_build = fixture.build(&apps, &commit(1), &[entry("notes", "Notes")], &[]);
    other_build.commit = commit(2);
    let Err(HandoverRefusal::Invalid(why)) = refused(&other_build) else {
        panic!("a catalog of another build is refused");
    };
    assert!(why.contains("not the commit"), "{why}");

    let mut missing = fixture.build(&apps, &commit(1), &[entry("notes", "Notes")], &[]);
    if let BuildOutcome::Applications { applications, .. } = &mut missing.outcome {
        applications.insert(
            "sketchpad".to_owned(),
            AppBuild::Built {
                executable: fixture.directory.path().join("nothing-here"),
                build_inputs: "a".repeat(64),
            },
        );
    }
    assert!(matches!(
        refused(&missing),
        Err(HandoverRefusal::Invalid(_))
    ));

    let mut undescribed = fixture.build(&apps, &commit(1), &[entry("notes", "Notes")], &[]);
    let extra = fixture.build(&apps, &commit(1), &[entry("drawing", "Drawing")], &[]);
    if let (
        BuildOutcome::Applications { applications, .. },
        BuildOutcome::Applications {
            applications: extra,
            ..
        },
    ) = (&mut undescribed.outcome, extra.outcome)
    {
        applications.extend(extra);
    }
    let Err(HandoverRefusal::Invalid(why)) = refused(&undescribed) else {
        panic!("an app the catalog does not describe is refused");
    };
    assert!(why.contains("were built"), "{why}");

    assert!(fixture.layer.builds().is_empty());
    assert_eq!(fixture.layer.changes(), 0);
    assert!(!fixture.locations.installed().exists());
}

#[test]
fn another_mutator_installing_is_left_to_it() {
    let fixture = fixture();
    let apps = fixture.list("apps");
    fixture.hand_over_apps(&apps, 1, &[entry("notes", "Notes")], START);
    fixture.layer.state().entries.clear();
    let reads = fixture.layer.state().reads;
    let other = fixture.acquire_install_lock(Wait::No);
    assert_eq!(fixture.keep(START + 1), LOCKED_LOOK);
    assert_eq!(
        fixture.layer.state().reads,
        reads,
        "the layer was not asked"
    );
    drop(other);
    fixture.keep(START + 2);
    assert_eq!(fixture.layer.builds(), layer_of(&[("notes", &commit(1))]));
}

#[test]
fn while_seeddesk_cannot_be_reached_a_build_waits_and_the_page_says_so() {
    let fixture = fixture();
    let apps = fixture.list("apps");
    fixture.layer.state().unreachable = true;
    assert_eq!(
        fixture.hand_over_apps(&apps, 1, &[entry("notes", "Notes")], START),
        InstallOutcome::Waiting
    );
    let waiting = fixture.report(&apps, INSTALL_REPORT).unwrap();
    assert!(waiting.failed);
    assert_eq!(
        waiting.message,
        "SeedDesk could not say which apps it has installed, so notes waits to be installed."
    );
    assert!(fixture.pauses.borrow().is_empty(), "nothing waits for it");

    fixture.layer.state().unreachable = false;
    assert_eq!(fixture.keep(START + 1), FETCH_INTERVAL);
    assert_eq!(fixture.layer.builds(), layer_of(&[("notes", &commit(1))]));
    assert!(!fixture.report(&apps, INSTALL_REPORT).unwrap().failed);
}

#[test]
fn an_app_the_desktop_does_not_offer_is_recorded_as_installed_but_not_offered() {
    let fixture = fixture();
    let apps = fixture.list("apps");
    fixture.hand_over_apps(&apps, 1, &[entry("notes", "Notes")], START);
    assert!(fixture.recorded(&apps).applications["notes"].offered);
    fixture.layer.state().room = 0;
    fixture.keep(START + 1);
    let recorded = fixture.recorded(&apps);
    assert_eq!(recorded.applications["notes"].installed, Some(commit(1)));
    assert!(!recorded.applications["notes"].offered);
}

#[test]
fn a_scoped_preview_does_not_change_or_rewrite_installation_records() {
    use std::os::unix::fs::MetadataExt;
    let fixture = fixture();
    let apps = fixture.list("apps");
    fixture.hand_over_apps(&apps, 1, &[entry("notes", "Notes")], START);
    let path = installation::record_path(&fixture.locations, &apps);
    let recorded = fixture.recorded(&apps);
    let bytes = fs::read(&path).unwrap();
    let inode = fs::metadata(&path).unwrap().ino();
    for suppressed in [true, false] {
        if suppressed {
            fixture
                .layer
                .state()
                .preview_suppressed
                .insert("notes".to_owned());
        } else {
            fixture.layer.state().preview_suppressed.clear();
        }
        fixture.keep(START + 1);
        assert_eq!(fixture.recorded(&apps), recorded);
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert_eq!(
            fs::metadata(&path).unwrap().ino(),
            inode,
            "the preview does not rewrite ownership"
        );
        assert!(fixture.recorded(&apps).applications["notes"].offered);
    }
}

#[test]
fn the_same_repository_commit_reinstalls_only_apps_whose_build_inputs_changed() {
    let fixture = fixture();
    let apps = fixture.list("apps");
    let entries = [entry("notes", "Notes"), entry("clock", "Clock")];
    let mut initial = fixture.build(&apps, &commit(1), &entries, &[]);
    if let BuildOutcome::Applications { applications, .. } = &mut initial.outcome {
        if let AppBuild::Built { build_inputs, .. } = applications.get_mut("clock").unwrap() {
            *build_inputs = "c".repeat(64);
        }
    }
    fixture.hand_over(&initial, START);
    assert_eq!(
        fixture.layer.changes(),
        1,
        "different app keys share one commit's change"
    );
    let first_changes = fixture.layer.changes();
    let mut rebuilt = initial.clone();
    if let BuildOutcome::Applications { applications, .. } = &mut rebuilt.outcome {
        if let AppBuild::Built { build_inputs, .. } = applications.get_mut("notes").unwrap() {
            *build_inputs = "b".repeat(64);
        }
    }
    fixture.hand_over(&rebuilt, START + 1);
    assert_eq!(fixture.layer.changes(), first_changes + 1);
    let change = fixture.layer.state().changes.last().unwrap().clone();
    assert_eq!(
        change
            .applications
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["notes"]
    );
    assert_eq!(change.build_inputs["notes"], "b".repeat(64));
    assert_eq!(
        fixture.recorded(&apps).applications["notes"].installed_inputs,
        Some("b".repeat(64))
    );
    fixture.hand_over(&rebuilt, START + 2);
    fixture.keep(START + 3);
    assert_eq!(
        fixture.layer.changes(),
        first_changes + 1,
        "unchanged input keys are a no-op"
    );
}

#[test]
fn an_installed_app_without_a_source_repository_is_updated_once_from_its_kept_build() {
    let fixture = fixture();
    let apps = fixture.list("apps");
    fixture.hand_over_apps(&apps, 1, &[entry("notes", "Notes")], START);
    fixture
        .layer
        .mutate_entry("notes", |held| held.application.repository = None);
    fixture.forget_outputs();
    let changes = fixture.layer.changes();
    fixture.keep(START + 1);
    assert_eq!(fixture.layer.changes(), changes + 1);
    assert_eq!(
        fixture.layer.read().unwrap()["notes"].repository.as_deref(),
        Some(apps.as_str())
    );
    fixture.keep(START + 2);
    assert_eq!(fixture.layer.changes(), changes + 1);
    assert_eq!(
        fixture.recorded(&apps).applications["notes"]
            .installed
            .as_deref(),
        Some(commit(1).as_str())
    );
}

#[test]
fn a_legacy_record_is_reinstalled_once_without_losing_its_ownership() {
    let fixture = fixture();
    let apps = fixture.list("apps");
    let build = fixture.build(&apps, &commit(1), &[entry("notes", "Notes")], &[]);
    fixture.hand_over(&build, START);
    fixture
        .layer
        .mutate_entry("notes", |held| held.inputs = None);
    fixture.edit_recorded(&apps, Wait::Yes, |record| {
        let app = record.applications.get_mut("notes").unwrap();
        app.build_inputs = None;
        app.installed_inputs = None;
    });
    let changes = fixture.layer.changes();
    fixture.hand_over(&build, START + 1);
    assert_eq!(fixture.layer.changes(), changes + 1);
    fixture.keep(START + 2);
    fixture.hand_over(&build, START + 3);
    assert_eq!(fixture.layer.changes(), changes + 1);
    assert_eq!(
        fixture.recorded(&apps).applications["notes"].installed_inputs,
        Some("a".repeat(64))
    );
}

#[test]
fn ownership_and_removal_never_match_another_input_identity_on_the_same_commit() {
    let fixture = fixture();
    let apps = fixture.list("apps");
    let build = fixture.build(&apps, &commit(1), &[entry("notes", "Notes")], &[]);
    fixture.hand_over(&build, START);
    fixture
        .layer
        .mutate_entry("notes", |held| held.inputs = Some("c".repeat(64)));
    let changes = fixture.layer.changes();
    fixture.hand_over(&build, START + 1);
    assert_eq!(
        fixture.layer.changes(),
        changes,
        "a different payload is not owned by this record"
    );
    configuration::remove(&fixture.locations, &apps).unwrap();
    fixture.keep(START + 2);
    assert_eq!(
        fixture.layer.changes(),
        changes,
        "uninstall leaves another owner alone"
    );
    assert_eq!(
        fixture.layer.state().entries["notes"].inputs,
        Some("c".repeat(64))
    );
}

#[test]
fn kept_payload_fences_precede_ownership_and_collection_and_failure_preserves_the_old_build() {
    use seeddesk_atomic_file::test_support::{with_sync, SyncKind};
    use std::rc::Rc;
    let fixture = Rc::new(fixture());
    let name = fixture.list("durability-fixture");
    fixture.hand_over_apps(&name, 1, &[entry("notes", "Notes")], START);
    let old = fixture.kept_builds(&name);
    let parent = fixture.locations.installation_directory(&name);
    let build = fixture.build(
        &name,
        &commit(2),
        &[entry("notes", "Notes"), entry("clock", "Clock")],
        &[],
    );
    let observations = Rc::new(RefCell::new(Vec::new()));
    let observed = Rc::clone(&observations);
    let observed_fixture = Rc::clone(&fixture);
    let observed_old = old.clone();
    let observed_name = name.clone();
    let observed_parent = parent.clone();
    let record_started = Cell::new(false);
    let ownership_fenced = Cell::new(false);
    with_sync(
        move |kind, path| {
            if !ownership_fenced.get() {
                assert!(
                    observed_old.is_subset(&observed_fixture.kept_builds(&observed_name)),
                    "old payloads stay through the ownership fence"
                );
            }
            if kind == SyncKind::File && path.parent() == Some(observed_parent.as_path()) {
                record_started.set(true);
            }
            if record_started.get() && kind == SyncKind::Directory && path == observed_parent {
                // This observer runs before the real sync. Old payloads
                // remain through this fence; later collection may remove them.
                ownership_fenced.set(true);
            }
            if path.starts_with(&observed_parent) {
                observed.borrow_mut().push((kind, path.to_owned()));
            }
            Ok(())
        },
        || fixture.hand_over(&build, START + 1),
    );
    let observations = Rc::try_unwrap(observations).unwrap().into_inner();
    let ownership = observations
        .iter()
        .position(|(kind, path)| *kind == SyncKind::File && path.parent() == Some(parent.as_path()))
        .unwrap();
    let payloads = observations
        .iter()
        .enumerate()
        .filter(|(_, (kind, path))| {
            *kind == SyncKind::File
                && path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("seeddesk-app-")
        })
        .collect::<Vec<_>>();
    assert_eq!(payloads.len(), 2);
    assert!(payloads.iter().all(|(index, _)| *index < ownership));
    assert!(observations[..ownership]
        .iter()
        .any(|(kind, path)| *kind == SyncKind::Directory
            && path == &installation::builds(&fixture.locations, &name)));
    assert!(
        !old.is_subset(&fixture.kept_builds(&name)),
        "collection follows durable ownership"
    );
    // Inject every fence in kept-build publication, before the ownership file.
    for failed_index in 0..ownership {
        let fixture = self::fixture();
        let name = fixture.list("failure-fixture");
        fixture.hand_over_apps(&name, 1, &[entry("notes", "Notes")], START);
        let old = fixture.kept_builds(&name);
        let before = fixture.recorded(&name);
        let parent = fixture.locations.installation_directory(&name);
        let count = Cell::new(0);
        let build = fixture.build(
            &name,
            &commit(2),
            &[entry("notes", "Notes"), entry("clock", "Clock")],
            &[],
        );
        let result = with_sync(
            move |_, path| {
                if path.starts_with(&parent) {
                    let index = count.get();
                    count.set(index + 1);
                    if index == failed_index {
                        return Err(io::Error::other("injected build fence failure"));
                    }
                }
                Ok(())
            },
            || fixture.try_hand_over(&build, START + 1),
        );
        assert!(
            matches!(result, Err(HandoverRefusal::Unkept(_))),
            "fence {failed_index}: {result:?}"
        );
        assert_eq!(fixture.recorded(&name), before);
        assert!(old.is_subset(&fixture.kept_builds(&name)));
        fixture.hand_over(&build, START + 2);
        assert_eq!(fixture.kept_builds(&name).len(), 1);
    }
}

#[test]
fn failed_record_flush_keeps_both_builds_until_a_later_settlement() {
    use seeddesk_atomic_file::test_support::{with_sync, SyncKind};
    let fixture = fixture();
    let name = fixture.list("flush-fixture");
    fixture.hand_over_apps(&name, 1, &[entry("notes", "Notes")], START);
    let old = fixture.kept_builds(&name);
    let newer = fixture.build(&name, &commit(2), &[entry("notes", "Notes")], &[]);
    let parent = fixture.locations.installation_directory(&name);
    let failed_parent = parent.clone();
    let record_phase = Cell::new(false);
    let result = with_sync(
        move |kind, path| {
            if kind == SyncKind::File && path.parent() == Some(failed_parent.as_path()) {
                record_phase.set(true);
            }
            if record_phase.get() && kind == SyncKind::Directory && path == failed_parent {
                Err(io::Error::other("uncertain record save"))
            } else {
                Ok(())
            }
        },
        || fixture.try_hand_over(&newer, START + 1),
    );
    assert!(matches!(result, Err(HandoverRefusal::Unkept(_))));
    assert_eq!(fixture.kept_builds(&name).len(), 2);
    assert!(old.is_subset(&fixture.kept_builds(&name)));
    let held = fixture.acquire_install_lock(Wait::Yes);
    let recorded = fixture.recorded(&name);
    let mut repositories = [Repository {
        name: name.clone(),
        listed: true,
        trust: RepositoryTrust::CoDev,
        before: recorded.clone(),
        installation: recorded,
        entries: BTreeMap::new(),
        problems: vec![],
    }];
    with_sync(
        |_, _| Err(io::Error::other("settlement failed")),
        || {
            fixture
                .installer(|installer| installer.finish(&held, &mut repositories, true, START + 2))
        },
    );
    assert_eq!(fixture.kept_builds(&name).len(), 2);
    fixture.installer(|installer| installer.finish(&held, &mut repositories, true, START + 3));
    assert_eq!(fixture.kept_builds(&name).len(), 1);
    // Subsequent keeper passes use this process's settlement, without fsync.
    with_sync(
        |_, _| panic!("already settled"),
        || {
            fixture
                .installer(|installer| installer.finish(&held, &mut repositories, true, START + 4))
        },
    );
}

#[track_caller]
fn seeddesk_commit(directory: &Path, label: &str) -> String {
    crate::test_git::commit_empty(directory, label)
}

/// Verify broker build confirmations on every handover and pass: stale builds against older
/// SeedDesk are withheld while rebuilds are pending, then confirmed once rebuilt while failed app
/// rebuilds are reported.
#[test]
fn the_broker_is_told_which_installed_builds_are_made_for_the_seeddesk_it_runs() {
    let fixture = fixture();
    let name = fixture.list("garden");
    let older = "1".repeat(40);
    let newer = "2".repeat(40);
    let clock = entry("clock", "Clock");
    let dial = entry("dial", "Dial");

    fixture.layer.run(&older);
    *fixture.seeddesk.borrow_mut() = older.clone();
    fixture.hand_over_apps(&name, 1, &[clock.clone(), dial.clone()], START);
    assert_eq!(
        fixture.layer.confirmations(),
        [BuildConfirmation {
            seeddesk: older.clone(),
            current: layer_of(&[("clock", &"a".repeat(64)), ("dial", &"a".repeat(64))]),
            failed: BTreeSet::new(),
        }]
    );

    fixture.layer.run(&format!("{newer}-release"));
    fixture.keep(START + 1);
    fixture.keep(START + 2);
    assert_eq!(fixture.layer.confirmations(), []);

    *fixture.seeddesk.borrow_mut() = newer.clone();
    fixture.hand_over(
        &fixture.build(&name, &commit(2), std::slice::from_ref(&clock), &["dial"]),
        START + 3,
    );
    let expected = BuildConfirmation {
        seeddesk: format!("{newer}-release"),
        current: layer_of(&[("clock", &"a".repeat(64))]),
        failed: BTreeSet::from(["dial".to_owned()]),
    };
    assert_eq!(
        fixture.layer.confirmations(),
        std::slice::from_ref(&expected)
    );
    // A later pass says the same again, which the broker takes as it stands.
    fixture.keep(START + 4);
    assert_eq!(fixture.layer.confirmations(), [expected]);
}

/// Verify `made_for` against canonical history: builds against newer SeedDesk commits count for an
/// earlier running build (earlier ones do not), and unknown broker builds are judged by canonical's
/// commit.
#[test]
fn builds_are_judged_made_for_the_running_seeddesk_by_canonical_history() {
    let fixture = fixture();
    let name = fixture.list("garden");
    let canonical = fixture.directory.path().join("seeddesk");
    let first = seeddesk_commit(&canonical, "first");
    let second = seeddesk_commit(&canonical, "second");
    *fixture.canonical.borrow_mut() = Some(canonical.clone());
    let clock = entry("clock", "Clock");

    *fixture.seeddesk.borrow_mut() = second.clone();
    fixture.layer.run(&first);
    fixture.hand_over_apps(&name, 1, std::slice::from_ref(&clock), START);
    assert_eq!(
        fixture.layer.confirmations().len(),
        1,
        "a build against a later SeedDesk is made for the earlier one"
    );

    *fixture.seeddesk.borrow_mut() = first.clone();
    fixture.hand_over_apps(&name, 2, std::slice::from_ref(&clock), START + 1);
    fixture.layer.run(&second);
    fixture.keep(START + 2);
    assert_eq!(
        fixture.layer.confirmations().len(),
        1,
        "the handover's own confirmation, while the broker still ran the earlier build"
    );
    fixture.keep(START + 3);
    assert_eq!(
        fixture.layer.confirmations(),
        [],
        "a build against an earlier SeedDesk is not made for a later one"
    );

    // A broker built from a checkout of its own: canonical's commit is.
    fixture.layer.run("unidentified-build");
    fixture.keep(START + 4);
    assert_eq!(fixture.layer.confirmations(), []);
    *fixture.seeddesk.borrow_mut() = second.clone();
    fixture.hand_over(&fixture.build(&name, &commit(3), &[clock], &[]), START + 5);
    assert_eq!(fixture.layer.confirmations().len(), 1);
}

#[test]
fn no_message_carries_a_title() {
    let fixture = fixture();
    let first = fixture.list("first");
    let second = fixture.list("second");
    let foreign = "x”. MARK y";
    fixture.hand_over_apps(&first, 1, &[entry("notes", foreign)], START);
    let build = fixture.build(&first, &commit(2), &[entry("clock", "Clock")], &["notes"]);
    assert_eq!(
        fixture.hand_over(&build, START + 1),
        InstallOutcome::Settled
    );
    fixture.hand_over_apps(&second, 1, &[entry("other", foreign)], START + 2);

    let built = fixture.report(&first, BUILD_REPORT).unwrap();
    assert!(built.failed);
    assert!(
        built.message.starts_with("notes could not be built"),
        "{}",
        built.message
    );
    assert!(!built.message.contains("MARK"), "{}", built.message);

    let installed = fixture.report(&second, INSTALL_REPORT).unwrap();
    assert!(installed.failed);
    assert!(
        installed
            .message
            .contains("other is not installed: notes, an app of “first”"),
        "{}",
        installed.message
    );
    assert!(!installed.message.contains("MARK"), "{}", installed.message);
}
