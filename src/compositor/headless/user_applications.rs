//! The persistent user application layer, end to end on a headless session:
//! a caller with no person present installing, replacing and removing
//! entries over the real generation-control connection; the broker copying,
//! probing and keeping their executables; the real generation handed the
//! catalog the layer is laid over, which it offers in its Start menu; and
//! the layer laid over again by `Super+W`, an app preview and a broker start.
//!
//! The executables are scripts that answer the build they were installed
//! with and run nothing. A headless session records a launch at the moment
//! its process would start (`launches.rs`), with the executable the registry
//! resolved it to, which is how a scenario sees which bytes a launch would
//! have run.

use super::generations::Bundle;
use super::launches::{HeadlessLaunch, StandIn, StartedLaunch};
use super::*;
use crate::desktop_protocol::{RepositoryApplication, REPOSITORY_CATALOG_SCHEMA};
use seeddesk_asset_approvals::ApprovedAppCapabilities;

const USER_BUILD: &str = "user-build-1";
const NEWER_USER_BUILD: &str = "user-build-2";
const PREVIEW_BUILD: &str = "preview-build-1";
const PREVIEW_ID: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// A session with three of SeedDesk's own applications — Calculator, a
/// picture viewer that opens PNG images and `.pic` files, and Notes — and the
/// generation-control endpoint a controller reaches.
struct Layered {
    session: HeadlessSession,
    control: HeadlessGenerationControl,
}

impl Layered {
    fn start() -> Self {
        Self::attach(HeadlessSession::start_with(
            HeadlessStart::default_display()
                .application(StandIn::repository("calculator", "Calculator", (400, 500)))
                .application(
                    StandIn::repository("picture-viewer", "Picture Viewer", (800, 600))
                        .opening(&["image/png"], &["pic"]),
                )
                .application(StandIn::repository("notes", "Notes", (600, 500)))
                .capture_logs(),
        ))
    }

    fn attach(mut session: HeadlessSession) -> Self {
        let control = session.attach_generation_control();
        Self { session, control }
    }

    fn restart(self) -> Self {
        Self::attach(self.session.restart())
    }

    #[track_caller]
    fn exchange(&mut self, request: serde_json::Value) -> serde_json::Value {
        let uid = self.session.runtime.application_session.uid;
        self.session
            .control_exchange(&self.control, &request, uid)
            .expect("a control answer")
    }

    fn update(
        &mut self,
        build: &str,
        applications: &[RepositoryApplication],
        removed: &[&str],
    ) -> serde_json::Value {
        let mut request = serde_json::json!({
            "version": GENERATION_CONTROL_VERSION,
            "command": "update_user_applications",
            "catalog": null,
            "applications": {},
            "removed": removed,
        });
        if !applications.is_empty() {
            let (catalog, executables) = self.write_applications("user", build, applications);
            request["catalog"] = serde_json::json!(catalog);
            request["applications"] = serde_json::json!(executables);
        }
        self.exchange(request)
    }

    fn listed(&mut self) -> serde_json::Value {
        self.exchange(serde_json::json!({
            "version": GENERATION_CONTROL_VERSION,
            "command": "user_applications",
        }))
    }

    /// A catalog document describing `applications` as one build of
    /// `build`, and an executable for each that answers that build.
    fn write_applications(
        &self,
        label: &str,
        build: &str,
        applications: &[RepositoryApplication],
    ) -> (PathBuf, BTreeMap<String, PathBuf>) {
        let directory = self
            .session
            .directory()
            .join("sources")
            .join(format!("{label}-{}", Uuid::new_v4()));
        fs::create_dir_all(&directory).expect("a directory for the built applications");
        let catalog = directory.join("catalog.json");
        seeddesk_atomic_file::write(
            &catalog,
            serde_json::to_vec(&RepositoryCatalog {
                schema: REPOSITORY_CATALOG_SCHEMA,
                build_id: build.to_owned(),
                applications: applications.to_vec(),
            })
            .expect("a catalog document"),
        )
        .expect("write the catalog");
        let executables = applications
            .iter()
            .map(|application| {
                let path = directory.join(format!("seeddesk-app-{}", application.id));
                seeddesk_atomic_file::write(
                    &path,
                    program(build, &format!("{label} {}", application.id)),
                )
                .expect("write the application");
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755))
                    .expect("make it executable");
                (application.id.clone(), path)
            })
            .collect();
        (catalog, executables)
    }

    /// The bytes a launch of `id` would run now.
    fn registered(&self, id: &str) -> String {
        let application = self
            .session
            .runtime
            .application_registry
            .applications
            .get(id)
            .unwrap_or_else(|| panic!("{id} is registered"));
        bytes_of(&application.executable)
    }

    fn catalogued(&self, id: &str) -> Option<&RepositoryApplication> {
        self.session
            .runtime
            .repository_catalog
            .applications
            .iter()
            .find(|application| application.id == id)
    }

    fn launch_from_the_menu(&mut self, name: &str) -> StartedLaunch {
        self.session.tap(keys::LEFT_META);
        self.session.type_text(name);
        let point = self.session.start_menu_entry(name);
        let before = self.session.launches().len();
        self.session.click(point);
        match &self.session.launches()[before..] {
            [HeadlessLaunch::Started(launch)] => launch.clone(),
            other => panic!("{name} launched {other:?}"),
        }
    }

    /// What the layer's store says it holds, as the next session reads it.
    fn kept(&self) -> serde_json::Value {
        let document = self
            .session
            .directory()
            .join(USER_APPLICATION_STORE)
            .join("layer.json");
        serde_json::from_slice(&fs::read(document).expect("the kept layer"))
            .expect("a layer document")
    }
}

/// An image standing in for one application's executable: it carries
/// `build` in its build identity slot and runs nothing. `marker` follows the
/// image, so a scenario can tell which bytes a launch would have run.
fn program(build: &str, marker: &str) -> Vec<u8> {
    super::generations::application_stand_in(build, marker)
}

fn bytes_of(path: &Path) -> String {
    String::from_utf8_lossy(&fs::read(path).expect("read the executable")).into_owned()
}

fn application(id: &str, title: &str) -> RepositoryApplication {
    RepositoryApplication {
        id: id.to_owned(),
        repository: None,
        title: title.to_owned(),
        description: format!("{title}, as the person built it"),
        keywords: Vec::new(),
        locales: Default::default(),
        artifact: format!("app-{id}"),
        icon_png: Vec::new(),
        width: 640,
        height: 480,
        background: false,
        open_path: false,
        command_argv: false,
        xwayland: false,
        type_ahead: false,
        noninteractive: false,
        unlisted: false,
        open_types: Vec::new(),
        open_extensions: Vec::new(),
        places: Vec::new(),
        capabilities: Default::default(),
    }
}

fn from_garden(mut application: RepositoryApplication) -> RepositoryApplication {
    application
        .repository
        .get_or_insert_with(|| "garden".to_owned());
    application
}

fn opening(id: &str, title: &str, types: &[&str]) -> RepositoryApplication {
    RepositoryApplication {
        open_path: true,
        open_types: types.iter().map(|value| (*value).to_owned()).collect(),
        ..application(id, title)
    }
}

fn kept_ids(layered: &Layered) -> Vec<String> {
    layered.kept()["entries"]
        .as_array()
        .expect("the kept entries")
        .iter()
        .map(|entry| {
            entry["application"]["id"]
                .as_str()
                .expect("an ID")
                .to_owned()
        })
        .collect()
}

/// Everything a refused change must leave as it was: the catalog the
/// generation is handed, the registry and its directory, and the store.
fn standing(layered: &Layered) -> (RepositoryCatalog, Vec<String>, PathBuf, serde_json::Value) {
    (
        layered.session.runtime.repository_catalog.clone(),
        layered
            .session
            .runtime
            .application_registry
            .applications
            .keys()
            .cloned()
            .collect(),
        layered
            .session
            .runtime
            .application_registry
            .directory
            .clone(),
        layered.kept(),
    )
}

fn assert_refused(
    layered: &Layered,
    before: &(RepositoryCatalog, Vec<String>, PathBuf, serde_json::Value),
    case: &str,
    refusal: &str,
    answer: &serde_json::Value,
) {
    assert_eq!(answer["status"], "rejected", "{case}: {answer}");
    let reason = answer["reason"].as_str().expect("a refusal reason");
    assert!(reason.contains(refusal), "{case}: {reason}");
    assert_eq!(&standing(layered), before, "{case} changed something");
}

fn listed_ids(answer: &serde_json::Value) -> Vec<(String, bool)> {
    answer["applications"]
        .as_array()
        .unwrap_or_else(|| panic!("a list of user applications: {answer}"))
        .iter()
        .map(|entry| {
            (
                entry["id"].as_str().expect("an ID").to_owned(),
                entry["laid_over"]
                    .as_bool()
                    .expect("whether it is laid over"),
            )
        })
        .collect()
}

/// Non-interactive layer install adds Sketchpad to Start and launches immediately while running
/// built-in apps keep their process and window.
/// The layered app survives Super+W reload and session restart until removed.
#[test]
fn a_user_application_joins_the_desktop_and_outlives_every_activation_and_a_restart() {
    seeddesk_test_seal::seal_test!();
    let mut layered = Layered::start();
    let canonical = layered
        .session
        .reload_canonical_generation("canonical", "built-in");
    let built_in = layered.registered("calculator");
    assert!(built_in.contains("built-in"), "{built_in}");
    assert_eq!(listed_ids(&layered.listed()), Vec::<(String, bool)>::new());

    let running = layered.launch_from_the_menu("Calculator");
    assert!(bytes_of(&running.executable).contains("built-in"));
    let mut calculator = layered.session.connect_launch(&running);
    calculator.create_window(&mut layered.session, "Running Calculator", (400, 500), None);
    let window = layered.session.window_id("Running Calculator");
    let generation = layered.session.generation_process_id();

    let own = application("sketchpad", "Sketchpad");
    let answer = layered.update(USER_BUILD, std::slice::from_ref(&own), &[]);
    assert_eq!(answer["status"], "user_applications", "{answer}");
    assert_eq!(listed_ids(&answer), [("sketchpad".to_owned(), true)]);
    assert_eq!(answer["applications"][0]["build_id"], USER_BUILD);
    assert!(layered.registered("sketchpad").contains("user sketchpad"));
    assert_eq!(
        layered.session.runtime.application_registry.applications["sketchpad"]
            .build_id
            .as_deref(),
        Some(USER_BUILD)
    );
    assert_eq!(layered.catalogued("sketchpad"), Some(&own));
    assert_eq!(
        layered.registered("calculator"),
        built_in,
        "SeedDesk's own Calculator stays what its launches start"
    );
    assert_eq!(
        layered.session.generation_process_id(),
        generation,
        "a change to the layer replaced the generation"
    );
    layered.session.roundtrip(&mut calculator);
    assert_eq!(
        layered.session.window_id("Running Calculator"),
        window,
        "the running Calculator lost its window"
    );
    assert_eq!(
        layered.session.runtime.active_generation.candidate_id, canonical,
        "a change to the layer is no generation activation"
    );
    assert_eq!(kept_ids(&layered), ["sketchpad"]);

    let sketchpad = layered.launch_from_the_menu("Sketchpad");
    assert!(bytes_of(&sketchpad.executable).contains("user sketchpad"));
    assert_eq!(sketchpad.build_id.as_deref(), Some(USER_BUILD));

    let reloaded = layered
        .session
        .reload_canonical_generation("reloaded", "built-in again");
    assert_eq!(
        layered.session.runtime.active_generation.candidate_id,
        reloaded
    );
    assert_ne!(layered.session.generation_process_id(), generation);
    assert!(layered.registered("sketchpad").contains("user sketchpad"));
    assert!(layered.registered("calculator").contains("built-in again"));
    assert_eq!(layered.catalogued("sketchpad"), Some(&own));

    let mut layered = layered.restart();
    assert!(layered.registered("sketchpad").contains("user sketchpad"));
    assert_eq!(layered.catalogued("sketchpad"), Some(&own));
    assert_eq!(
        listed_ids(&layered.listed()),
        [("sketchpad".to_owned(), true)]
    );

    let answer = layered.update(USER_BUILD, &[], &["sketchpad"]);
    assert_eq!(
        listed_ids(&answer),
        Vec::<(String, bool)>::new(),
        "{answer}"
    );
    assert!(layered.catalogued("sketchpad").is_none());
    assert!(!layered
        .session
        .runtime
        .application_registry
        .applications
        .contains_key("sketchpad"));
    let mut layered = layered.restart();
    assert!(layered.catalogued("sketchpad").is_none());
    assert_eq!(listed_ids(&layered.listed()), Vec::<(String, bool)>::new());
}

/// Refuses whole (leaving layer, store, catalog, and registry unchanged, naming each bad entry per
/// line) on built-in ID/name collisions, Start/search/Open-with opt-outs, duplicate file-type
/// claims, build mismatches, or unknown removals.
/// Laid entries take over a built-in's file-type claim until removed.
#[test]
fn the_layer_takes_claims_and_refuses_what_would_stand_in_for_seeddesks_own() {
    seeddesk_test_seal::seal_test!();
    let mut layered = Layered::start();
    let built_in = layered.registered("calculator");

    let answer = layered.update(
        USER_BUILD,
        &[opening("drawing", "Drawing", &["image/png"])],
        &[],
    );
    assert_eq!(answer["status"], "user_applications", "{answer}");
    let viewer = layered
        .catalogued("picture-viewer")
        .expect("the picture viewer");
    assert!(viewer.open_types.is_empty(), "{viewer:?}");
    assert_eq!(
        viewer.open_extensions,
        ["pic"],
        "an unclaimed extension stays"
    );
    assert_eq!(
        layered
            .catalogued("drawing")
            .map(|drawing| &drawing.open_types),
        Some(&vec!["image/png".to_owned()])
    );

    let before = standing(&layered);
    let declared = layered
        .session
        .runtime
        .wayland
        .desktop
        .manifest
        .applications
        .iter()
        .map(|spec| spec.id.clone())
        .find(|id| crate::repository_apps::valid_repository_app_id(id))
        .expect("the generation declares an application of its own");
    let mut unlisted = application("quiet", "Quiet");
    unlisted.unlisted = true;
    for (case, applications, refusal) in [
        (
            "an application SeedDesk catalogs itself",
            vec![application("calculator", "My Calculator")],
            "user application \"calculator\" may not stand beside SeedDesk's own applications: SeedDesk has an app of its own with the same ID",
        ),
        (
            "an application SeedDesk declares itself",
            vec![application(&declared, "Not Its Own")],
            "may not stand beside SeedDesk's own applications: SeedDesk has a program of its own with the same ID",
        ),
        (
            "an application with the name of SeedDesk's own",
            vec![application("my-notes", "NOTES")],
            "user application \"my-notes\" may not stand beside SeedDesk's own applications: SeedDesk's own app \u{201c}Notes\u{201d} has the same name",
        ),
        (
            "an application asking to be left out of the menus",
            vec![unlisted.clone()],
            "user application \"quiet\" may not stand beside SeedDesk's own applications: it asks to be left out of Start, search and Open with",
        ),
    ] {
        let answer = layered.update(USER_BUILD, &applications, &[]);
        assert_refused(&layered, &before, case, refusal, &answer);
    }
    let answer = layered.update(
        USER_BUILD,
        &[
            application("calculator", "My Calculator"),
            application("sketchpad", "Sketchpad"),
            unlisted,
        ],
        &[],
    );
    assert_refused(
        &layered,
        &before,
        "a change installing refused and acceptable applications together",
        "may not stand beside",
        &answer,
    );
    let lines = answer["reason"]
        .as_str()
        .expect("a refusal reason")
        .lines()
        .collect::<Vec<_>>();
    assert_eq!(lines.len(), 2, "one line for each refused entry: {lines:?}");
    assert!(lines[0].starts_with("user application \"calculator\" may not stand beside"));
    assert!(lines[1].starts_with("user application \"quiet\" may not stand beside"));
    assert_eq!(layered.registered("calculator"), built_in);

    let answer = layered.update(
        USER_BUILD,
        &[opening("painter", "Painter", &["image/png"])],
        &[],
    );
    assert_refused(
        &layered,
        &before,
        "two entries claiming one file type",
        "image/png",
        &answer,
    );

    let (catalog, executables) = layered.write_applications(
        "misbuilt",
        USER_BUILD,
        &[application("misbuilt", "Misbuilt")],
    );
    seeddesk_atomic_file::write(
        &executables["misbuilt"],
        program(NEWER_USER_BUILD, "misbuilt"),
    )
    .expect("rebuild the application");
    fs::set_permissions(&executables["misbuilt"], fs::Permissions::from_mode(0o755))
        .expect("make it executable");
    let answer = layered.exchange(serde_json::json!({
        "version": GENERATION_CONTROL_VERSION,
        "command": "update_user_applications",
        "catalog": catalog,
        "applications": executables,
        "removed": [],
    }));
    assert_refused(
        &layered,
        &before,
        "an executable answering another build",
        NEWER_USER_BUILD,
        &answer,
    );

    let answer = layered.update(USER_BUILD, &[], &["calculator"]);
    assert_refused(
        &layered,
        &before,
        "removing an entry nobody installed",
        "is not installed",
        &answer,
    );

    let answer = layered.exchange(serde_json::json!({
        "version": GENERATION_CONTROL_VERSION,
        "command": "update_user_applications",
        "catalog": null,
        "applications": { "stray": "/bin/true" },
        "removed": [],
    }));
    assert_refused(
        &layered,
        &before,
        "a change without a catalog for what it installs",
        "catalog",
        &answer,
    );

    let answer = layered.update(USER_BUILD, &[], &["drawing"]);
    assert_eq!(
        listed_ids(&answer),
        Vec::<(String, bool)>::new(),
        "{answer}"
    );
    assert_eq!(
        layered
            .catalogued("picture-viewer")
            .map(|viewer| viewer.open_types.clone()),
        Some(vec!["image/png".to_owned()])
    );
}

/// App previews replace the base under the layer: a colliding built-in ID keeps the user entry
/// installed-but-unlaid (launches run SeedDesk's) and re-lays it once a later desktop drops the
/// built-in (e.g., moved-out app).
/// Updating another user entry keeps existing layer entries intact.
#[test]
fn an_app_preview_changes_what_lies_under_the_layer() {
    seeddesk_test_seal::seal_test!();
    let mut layered = Layered::start();
    let canonical = layered
        .session
        .reload_canonical_generation("canonical", "built-in");
    let answer = layered.update(
        USER_BUILD,
        &[
            application("notebook", "Notebook"),
            application("sketchpad", "Sketchpad"),
        ],
        &[],
    );
    assert_eq!(answer["status"], "user_applications", "{answer}");
    // What the registry holds for Sketchpad now: a later registry carries
    // the same inode over by a link, laid over or not, and the directory it
    // is read from here is retired once a later one replaces it.
    let sketchpad_executable = |layered: &Layered| {
        layered
            .session
            .runtime
            .application_registry
            .user_layer
            .executables["sketchpad"]
            .clone()
    };
    let sketchpad = sketchpad_executable(&layered);
    let sketchpad_bytes = fs::read(&sketchpad).expect("Sketchpad's executable");
    let sketchpad_inode = fs::metadata(&sketchpad)
        .expect("Sketchpad's executable")
        .ino();

    let (catalog, executables) = layered.write_applications(
        "preview",
        PREVIEW_BUILD,
        &[application("sketchpad", "SeedDesk Sketchpad")],
    );
    let answer = layered.exchange(serde_json::json!({
        "version": GENERATION_CONTROL_VERSION,
        "command": "activate_applications",
        "preview_id": PREVIEW_ID,
        "build_id": PREVIEW_BUILD,
        "catalog": catalog,
        "applications": executables,
        "removed": [],
    }));
    assert_eq!(answer["status"], "activated", "{answer}");
    assert_eq!(
        layered.session.runtime.active_generation.candidate_id,
        PREVIEW_ID
    );
    assert!(layered
        .registered("sketchpad")
        .contains("preview sketchpad"));
    assert_eq!(
        layered
            .catalogued("sketchpad")
            .map(|sketchpad| sketchpad.title.as_str()),
        Some("SeedDesk Sketchpad")
    );
    assert_eq!(
        listed_ids(&layered.listed()),
        [
            ("notebook".to_owned(), true),
            ("sketchpad".to_owned(), false)
        ],
        "the person's Sketchpad stays installed, beside nothing"
    );
    assert_eq!(kept_ids(&layered), ["notebook", "sketchpad"]);

    let answer = layered.update(
        NEWER_USER_BUILD,
        &[application("notebook", "Notebook")],
        &[],
    );
    assert_eq!(answer["status"], "user_applications", "{answer}");
    assert_eq!(answer["applications"][0]["build_id"], NEWER_USER_BUILD);
    assert_eq!(answer["applications"][1]["build_id"], USER_BUILD);
    assert!(layered.registered("notebook").contains("user notebook"));
    assert!(layered
        .registered("sketchpad")
        .contains("preview sketchpad"));
    let unchanged = sketchpad_executable(&layered);
    assert_eq!(
        fs::read(&unchanged).expect("Sketchpad's executable"),
        sketchpad_bytes
    );
    assert_eq!(
        fs::metadata(&unchanged)
            .expect("Sketchpad's executable")
            .ino(),
        sketchpad_inode,
        "an unchanged user application is carried over by a link, not copied again"
    );

    layered.session.press_reload();
    assert_eq!(
        layered.session.runtime.active_generation.candidate_id,
        canonical
    );
    assert!(layered.registered("sketchpad").contains("user sketchpad"));
    assert_eq!(
        layered
            .catalogued("sketchpad")
            .map(|sketchpad| sketchpad.title.as_str()),
        Some("Sketchpad")
    );
    assert_eq!(
        listed_ids(&layered.listed()),
        [
            ("notebook".to_owned(), true),
            ("sketchpad".to_owned(), true)
        ]
    );
}

/// Multi-build preview combines SeedDesk and asset-repo catalogs/commits: each executable must
/// match its catalog's build, activating under the preview's build while each app retains its own
/// build in the registry.
/// Any catalog/executable mismatch atomically changes nothing.
#[test]
fn one_app_preview_replaces_the_applications_of_several_builds_together() {
    seeddesk_test_seal::seal_test!();
    let mut layered = Layered::start();
    layered
        .session
        .reload_canonical_generation("canonical", "built-in");
    let answer = layered.update(USER_BUILD, &[application("sketchpad", "Sketchpad")], &[]);
    assert_eq!(answer["status"], "user_applications", "{answer}");
    let (first_catalog, first) = layered.write_applications(
        "first",
        "build-one",
        &[application("calculator", "Calculator One")],
    );
    let (second_catalog, second) =
        layered.write_applications("second", "build-two", &[application("notes", "Notes Two")]);
    let (stray_catalog, stray) = layered.write_applications(
        "stray",
        "build-two",
        &[application("calculator", "Calculator Two")],
    );
    let request = |catalogs: serde_json::Value, applications: serde_json::Value| {
        serde_json::json!({
            "version": GENERATION_CONTROL_VERSION,
            "command": "activate_application_builds",
            "preview_id": PREVIEW_ID,
            "build_id": "preview-of-builds",
            "catalogs": catalogs,
            "applications": applications,
            "removed": ["picture-viewer"],
        })
    };

    let before = standing(&layered);
    for (case, catalogs, applications, refusal) in [
        (
            "an executable of another build than its catalog's",
            serde_json::json!({"build-one": first_catalog}),
            serde_json::json!({"calculator": stray["calculator"]}),
            "reports build \"build-two\", not the requested build \"build-one\"",
        ),
        (
            "an application two builds describe",
            serde_json::json!({"build-one": first_catalog, "build-two": stray_catalog}),
            serde_json::json!({"calculator": first["calculator"]}),
            "is described by both build",
        ),
        (
            "a catalog of another build than the one it is given for",
            serde_json::json!({"build-three": first_catalog}),
            serde_json::json!({"calculator": first["calculator"]}),
            "does not match requested build \"build-three\"",
        ),
        (
            "an application no catalog describes",
            serde_json::json!({"build-one": first_catalog}),
            serde_json::json!({"calculator": first["calculator"], "notes": second["notes"]}),
            "\"notes\" names no build it must answer",
        ),
    ] {
        let answer = layered.exchange(request(catalogs, applications));
        assert_refused(&layered, &before, case, refusal, &answer);
    }

    let answer = layered.exchange(request(
        serde_json::json!({"build-one": first_catalog, "build-two": second_catalog}),
        serde_json::json!({"calculator": first["calculator"], "notes": second["notes"]}),
    ));
    assert_eq!(answer["status"], "activated", "{answer}");
    assert_eq!(answer["candidate_id"], PREVIEW_ID);
    assert_eq!(answer["build_id"], "preview-of-builds");
    let active = &layered.session.runtime.active_generation;
    assert_eq!(active.candidate_id, PREVIEW_ID);
    assert_eq!(active.build_id, "preview-of-builds");
    let registry = &layered.session.runtime.application_registry.applications;
    assert_eq!(
        registry["calculator"].build_id.as_deref(),
        Some("build-one")
    );
    assert_eq!(registry["notes"].build_id.as_deref(), Some("build-two"));
    assert!(!registry.contains_key("picture-viewer"));
    assert!(layered
        .registered("calculator")
        .contains("first calculator"));
    assert!(layered.registered("notes").contains("second notes"));
    assert!(layered.registered("sketchpad").contains("user sketchpad"));
    assert_eq!(
        layered
            .catalogued("calculator")
            .map(|entry| entry.title.as_str()),
        Some("Calculator One")
    );
    assert_eq!(
        layered
            .catalogued("notes")
            .map(|entry| entry.title.as_str()),
        Some("Notes Two")
    );
    assert!(layered.catalogued("picture-viewer").is_none());
}

#[test]
fn unreadable_user_applications_refuse_reads_and_installs_without_losing_payloads() {
    seeddesk_test_seal::seal_test!();
    let mut layered = Layered::start();
    assert_eq!(
        layered.update(USER_BUILD, &[application("sketchpad", "Sketchpad")], &[])["status"],
        "user_applications"
    );
    let store = user_application_store_beside(&layered.session.runtime.desktop_store.path);
    let document = store.join(crate::locations::USER_APPLICATION_DOCUMENT_NAME);
    let valid: serde_json::Value = serde_json::from_slice(&fs::read(&document).unwrap()).unwrap();
    let payload = store
        .join(valid["executables"].as_str().unwrap())
        .join("app-sketchpad");
    let bytes = fs::read(&payload).unwrap();
    seeddesk_atomic_file::write(&document, b"{broken").unwrap();
    let mut layered = layered.restart();
    let before = fs::read_dir(&store).unwrap().count();
    for answer in [
        layered.listed(),
        layered.update(NEWER_USER_BUILD, &[application("new-app", "New App")], &[]),
    ] {
        assert_eq!(answer["status"], "rejected", "{answer}");
        assert!(answer["reason"]
            .as_str()
            .unwrap()
            .contains("left unchanged"));
    }
    assert_eq!(fs::read(&document).unwrap(), b"{broken");
    assert_eq!(fs::read(&payload).unwrap(), bytes);
    assert_eq!(fs::read_dir(&store).unwrap().count(), before);
    assert!(layered
        .session
        .runtime
        .application_registry
        .applications
        .contains_key("calculator"));
    let _layered = layered.restart();
    assert_eq!(fs::read(&document).unwrap(), b"{broken");
    assert_eq!(fs::read(&payload).unwrap(), bytes);
}

impl Layered {
    fn list(&self, names: &[&str]) {
        let path = self
            .session
            .runtime
            .application_session
            .home
            .join(".config/seeddesk/app-repositories.json");
        fs::create_dir_all(path.parent().expect("the list's folder")).expect("the list's folder");
        let repositories = names
            .iter()
            .map(|name| serde_json::json!({"name": name, "url": format!("https://example.invalid/{name}.git")}))
            .collect::<Vec<_>>();
        seeddesk_atomic_file::write(
            &path,
            serde_json::to_vec(&serde_json::json!({"schema": 1, "repositories": repositories}))
                .expect("a list"),
        )
        .expect("write the list");
    }

    /// Writes a Schema 2 asset repository list with explicit trust modes and
    /// optional approved commits.
    fn list_v2(&self, entries: &[(&str, &str, Option<&str>)]) {
        let path = self
            .session
            .runtime
            .application_session
            .home
            .join(".config/seeddesk/app-repositories.json");
        fs::create_dir_all(path.parent().expect("the list's folder")).expect("the list's folder");
        let repositories = entries
            .iter()
            .map(|(name, trust, approved_commit)| {
                let mut entry = serde_json::json!({
                    "name": name,
                    "url": format!("https://example.invalid/{name}.git"),
                    "trust": trust,
                });
                if let Some(commit) = approved_commit {
                    entry["approved_commit"] = serde_json::json!(commit);
                }
                entry
            })
            .collect::<Vec<_>>();
        seeddesk_atomic_file::write(
            &path,
            serde_json::to_vec(&serde_json::json!({"schema": 2, "repositories": repositories}))
                .expect("a list"),
        )
        .expect("write the list");
    }
}

impl Layered {
    fn approve(&self, repository: &str, commit: &str, apps: &[(&str, ApprovedAppCapabilities)]) {
        self.write_approvals(&seeddesk_asset_approvals::approvals::render(
            &seeddesk_asset_approvals::Approvals {
                repositories: BTreeMap::from([(
                    seeddesk_asset_approvals::RepositoryName::parse(repository)
                        .expect("a repository name"),
                    seeddesk_asset_approvals::ApprovedRepository::new(
                        commit,
                        seeddesk_asset_approvals::RiskLevel::NetworkAccess,
                        apps.iter()
                            .map(|(id, asks)| ((*id).to_owned(), asks.clone()))
                            .collect(),
                        BTreeSet::new(),
                        1,
                    )
                    .expect("a valid approval"),
                )]),
            },
        ));
    }

    fn spoil_approvals(&self) {
        self.write_approvals(b"{ not an approvals record");
    }

    fn write_approvals(&self, bytes: &[u8]) {
        self.write_under_home(
            seeddesk_asset_approvals::approvals::APPROVALS_UNDER_HOME,
            bytes,
        );
    }

    fn write_theme_modules(&self, bytes: &[u8]) {
        self.write_under_home(
            seeddesk_asset_approvals::theme_modules::THEME_MODULES_UNDER_HOME,
            bytes,
        );
    }

    fn write_under_home(&self, path: &str, bytes: &[u8]) {
        let home = &self.session.runtime.application_session.home;
        let path = home.join(path);
        fs::create_dir_all(path.parent().expect("the list's folder")).expect("the list's folder");
        seeddesk_atomic_file::write(&path, bytes).expect("write the approvals");
    }

    /// Whether launches of `id` start a layer entry now.
    fn laid(&self, id: &str) -> bool {
        self.session
            .runtime
            .application_registry
            .user_layer
            .laid
            .contains(id)
    }

    fn adopted(&mut self, repository: &str, approved: Option<&str>) {
        self.session.wait_for(
            "the broker to read the changed list",
            |session| match &session.runtime.user_applications.listing {
                RepositoryListing::Listed(listed) => listed
                    .repositories
                    .get(repository)
                    .is_some_and(|entry| entry.approved_commit.as_deref() == approved),
                RepositoryListing::Unknown => false,
            },
        );
    }

    /// Waits until the broker adopts a readable (Some(commit) for repository) or unreadable (None)
    /// approvals record.
    fn adopted_approvals(&mut self, repository: &str, commit: Option<&str>) {
        self.session.wait_for(
            "the broker to read the changed approvals",
            |session| match &session.runtime.user_applications.listing {
                RepositoryListing::Listed(listed) => match (&listed.approvals, commit) {
                    (None, None) => true,
                    (Some(approvals), Some(commit)) => approvals
                        .named(repository)
                        .is_some_and(|record| record.commit == commit),
                    _ => false,
                },
                RepositoryListing::Unknown => false,
            },
        );
    }
}

const COMMIT_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const COMMIT_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const COMMIT_C: &str = "cccccccccccccccccccccccccccccccccccccccc";

fn reaching(domain: &str) -> ApprovedAppCapabilities {
    ApprovedAppCapabilities {
        capabilities: seeddesk_asset_approvals::AppCapabilities {
            network: seeddesk_asset_approvals::NetworkCapability::Domains {
                domains: vec![domain.to_owned()],
            },
            ..Default::default()
        },
        ..Default::default()
    }
}

fn reaching_app(id: &str, title: &str, domain: &str) -> RepositoryApplication {
    let mut application = from("community", application(id, title));
    application.capabilities.network = crate::desktop_protocol::NetworkCapability::Domains {
        domains: vec![domain.to_owned()],
    };
    application
}

/// Removing and re-adding an external repository clears its approved commit so previously installed
/// apps stay unlaid immediately and across restarts until re-approved.
#[test]
fn an_external_repository_added_again_lays_nothing_until_a_commit_is_approved() {
    seeddesk_test_seal::seal_test!();
    let mut layered = Layered::start();
    layered.list_v2(&[("community", "external", Some(COMMIT_A))]);
    layered.approve(
        "community",
        COMMIT_A,
        &[("tool", ApprovedAppCapabilities::default())],
    );
    let tool = from("community", application("tool", "Tool"));
    let answer = layered.update(COMMIT_A, std::slice::from_ref(&tool), &[]);
    assert_eq!(listed_ids(&answer), [("tool".to_owned(), true)], "{answer}");
    assert!(layered.laid("tool"));

    layered.list_v2(&[]);
    layered
        .session
        .wait_for("the removed repository's app to leave", |session| {
            !session
                .runtime
                .application_registry
                .applications
                .contains_key("tool")
        });

    layered.list_v2(&[("community", "external", None)]);
    layered.adopted("community", None);
    assert!(!layered.laid("tool"));
    assert!(!layered
        .session
        .runtime
        .application_registry
        .applications
        .contains_key("tool"));
    assert_eq!(listed_ids(&layered.listed()), [("tool".to_owned(), false)]);

    let mut layered = layered.restart();
    assert!(
        !layered.laid("tool"),
        "the next session lays nothing either"
    );
    assert_eq!(layered.catalogued("tool"), None);
    assert!(!layered
        .session
        .runtime
        .background_halves
        .contains_key("tool"));

    layered.approve(
        "community",
        COMMIT_A,
        &[("tool", ApprovedAppCapabilities::default())],
    );
    layered.list_v2(&[("community", "external", Some(COMMIT_A))]);
    layered
        .session
        .wait_for("the approved app to return", |session| {
            session
                .runtime
                .application_registry
                .user_layer
                .laid
                .contains("tool")
        });
    assert_eq!(layered.catalogued("tool"), Some(&tool));
}

/// Approving an update keeps the older installed build laid while the new commit builds only if it
/// requests no capabilities beyond the new approval; once built, the new commit's build is laid.
#[test]
fn an_approved_update_keeps_the_older_build_running_until_it_is_built() {
    seeddesk_test_seal::seal_test!();
    let mut layered = Layered::start();
    layered.list_v2(&[("community", "external", Some(COMMIT_A))]);
    layered.approve(
        "community",
        COMMIT_A,
        &[("fetcher", reaching("api.example.org"))],
    );
    let fetcher = reaching_app("fetcher", "Fetcher", "api.example.org");
    let answer = layered.update(COMMIT_A, std::slice::from_ref(&fetcher), &[]);
    assert_eq!(
        listed_ids(&answer),
        [("fetcher".to_owned(), true)],
        "{answer}"
    );

    layered.approve(
        "community",
        COMMIT_B,
        &[("fetcher", reaching("api.example.org"))],
    );
    layered.list_v2(&[("community", "external", Some(COMMIT_B))]);
    layered.adopted("community", Some(COMMIT_B));
    layered.adopted_approvals("community", Some(COMMIT_B));
    assert!(layered.laid("fetcher"), "the older build keeps running");
    assert!(layered.launch_from_the_menu("Fetcher").executable.exists());

    let answer = layered.update(COMMIT_B, std::slice::from_ref(&fetcher), &[]);
    assert_eq!(
        listed_ids(&answer),
        [("fetcher".to_owned(), true)],
        "{answer}"
    );
    assert_eq!(
        layered.session.runtime.user_applications.entries["fetcher"].build_id,
        COMMIT_B
    );
}

/// Fail-closed capability check: a narrowing approval update immediately unlays the older build,
/// and an unreadable approvals record withholds both old and newly installed builds until a
/// readable record returns.
#[test]
fn a_narrowing_update_or_an_unreadable_record_withholds_the_older_build_at_once() {
    seeddesk_test_seal::seal_test!();
    let mut layered = Layered::start();
    layered.list_v2(&[("community", "external", Some(COMMIT_A))]);
    layered.approve(
        "community",
        COMMIT_A,
        &[("fetcher", reaching("api.example.org"))],
    );
    let fetcher = reaching_app("fetcher", "Fetcher", "api.example.org");
    let answer = layered.update(COMMIT_A, std::slice::from_ref(&fetcher), &[]);
    assert_eq!(
        listed_ids(&answer),
        [("fetcher".to_owned(), true)],
        "{answer}"
    );

    layered.approve(
        "community",
        COMMIT_B,
        &[("fetcher", reaching("other.example.org"))],
    );
    layered.list_v2(&[("community", "external", Some(COMMIT_B))]);
    layered
        .session
        .wait_for("the older build that asks for more to leave", |session| {
            !session
                .runtime
                .application_registry
                .user_layer
                .laid
                .contains("fetcher")
        });
    assert_eq!(layered.catalogued("fetcher"), None);
    assert_eq!(
        listed_ids(&layered.listed()),
        [("fetcher".to_owned(), false)]
    );

    layered.approve(
        "community",
        COMMIT_C,
        &[("fetcher", reaching("api.example.org"))],
    );
    layered.list_v2(&[("community", "external", Some(COMMIT_C))]);
    layered
        .session
        .wait_for("the older build within the approval to return", |session| {
            session
                .runtime
                .application_registry
                .user_layer
                .laid
                .contains("fetcher")
        });
    layered.spoil_approvals();
    layered.session.wait_for(
        "the older build to leave with an unreadable record",
        |session| {
            !session
                .runtime
                .application_registry
                .user_layer
                .laid
                .contains("fetcher")
        },
    );

    let answer = layered.update(COMMIT_C, std::slice::from_ref(&fetcher), &[]);
    assert_eq!(
        listed_ids(&answer),
        [("fetcher".to_owned(), false)],
        "{answer}"
    );
    assert!(!layered.laid("fetcher"));
    layered.approve(
        "community",
        COMMIT_C,
        &[("fetcher", reaching("api.example.org"))],
    );
    layered.session.wait_for(
        "the approved commit's build to return with a readable record",
        |session| {
            session
                .runtime
                .application_registry
                .user_layer
                .laid
                .contains("fetcher")
        },
    );
}

/// When the repository list is unreadable, installed apps stay laid (not withheld) but count as
/// external, returning any file-type claims taken from built-in apps.
#[test]
fn an_unreadable_list_counts_every_repository_app_as_external() {
    seeddesk_test_seal::seal_test!();
    let mut layered = Layered::start();
    layered.list_v2(&[("mine", "co_dev", None)]);
    let mut viewer = from("mine", opening("my-viewer", "My Viewer", &["image/png"]));
    viewer.open_extensions = vec!["pic".to_owned()];
    let answer = layered.update(USER_BUILD, std::slice::from_ref(&viewer), &[]);
    assert_eq!(
        listed_ids(&answer),
        [("my-viewer".to_owned(), true)],
        "{answer}"
    );
    let picture_viewer = layered
        .catalogued("picture-viewer")
        .expect("picture-viewer");
    assert!(picture_viewer.open_types.is_empty(), "{picture_viewer:?}");
    let trust = |layered: &Layered| {
        layered.session.runtime.application_registry.applications["my-viewer"]
            .app_sandbox
            .as_ref()
            .map(|sandbox| sandbox.trust)
    };
    assert_eq!(trust(&layered), Some(RepositoryTrust::CoDev));

    let path = layered
        .session
        .runtime
        .application_session
        .home
        .join(".config/seeddesk/app-repositories.json");
    seeddesk_atomic_file::write(&path, "not a list").expect("write an unreadable list");
    layered
        .session
        .wait_for("the built-in's claims to return", |session| {
            session
                .runtime
                .repository_catalog
                .applications
                .iter()
                .find(|application| application.id == "picture-viewer")
                .is_some_and(|viewer| viewer.open_types == ["image/png"])
        });
    assert!(
        layered.laid("my-viewer"),
        "an unreadable list withholds nothing"
    );
    assert_eq!(trust(&layered), Some(RepositoryTrust::External));
    let laid = layered.catalogued("my-viewer").expect("my-viewer");
    assert!(laid.open_types.is_empty(), "{laid:?}");
    assert!(laid.open_extensions.is_empty(), "{laid:?}");
}

fn from(repository: &str, application: RepositoryApplication) -> RepositoryApplication {
    RepositoryApplication {
        repository: Some(repository.to_owned()),
        ..application
    }
}

/// Unlisting a repository immediately unlays its apps without Mutator involvement while keeping
/// them in the store (and refusing new installs from it) until removed; re-listing lays them again.
/// Built-in and repository-less apps are never withheld.
#[test]
fn apps_of_a_repository_taken_off_the_list_leave_the_desktop_at_once_and_at_every_start() {
    seeddesk_test_seal::seal_test!();
    let mut layered = Layered::start();
    let built_in = layered.registered("calculator");
    layered.list(&["team"]);
    let sketchpad = from("team", application("sketchpad", "Sketchpad"));
    let drawing = from("team", application("drawing", "Drawing"));
    let answer = layered.update(
        USER_BUILD,
        &[
            sketchpad.clone(),
            drawing.clone(),
            application("notebook", "Notebook"),
        ],
        &[],
    );
    assert_eq!(answer["status"], "user_applications", "{answer}");
    assert!(layered.registered("sketchpad").contains("user sketchpad"));
    assert_eq!(layered.catalogued("sketchpad"), Some(&sketchpad));
    assert_eq!(layered.catalogued("drawing"), Some(&drawing));
    let generation = layered.session.generation_process_id();

    layered.list(&[]);
    layered.session.wait_for(
        "the removed repository's apps to leave the desktop",
        |session| {
            let applications = &session.runtime.application_registry.applications;
            !applications.contains_key("sketchpad") && !applications.contains_key("drawing")
        },
    );
    assert_eq!(
        layered.registered("calculator"),
        built_in,
        "SeedDesk's own Calculator stays what its launches start"
    );
    assert_eq!(layered.catalogued("sketchpad"), None);
    assert_eq!(layered.catalogued("drawing"), None);
    assert!(layered.catalogued("notebook").is_some());
    assert_eq!(
        listed_ids(&layered.listed()),
        [
            ("drawing".to_owned(), false),
            ("notebook".to_owned(), true),
            ("sketchpad".to_owned(), false)
        ]
    );
    assert_eq!(kept_ids(&layered), ["drawing", "notebook", "sketchpad"]);
    assert_eq!(
        layered.session.generation_process_id(),
        generation,
        "leaving the apps out replaced the generation"
    );
    let refused = layered.update(NEWER_USER_BUILD, std::slice::from_ref(&sketchpad), &[]);
    assert_eq!(refused["status"], "rejected", "{refused}");
    assert!(
        refused["reason"]
            .as_str()
            .expect("a refusal reason")
            .contains("no longer listed"),
        "{refused}"
    );

    let mut layered = layered.restart();
    assert!(!layered
        .session
        .runtime
        .application_registry
        .applications
        .contains_key("sketchpad"));
    assert_eq!(layered.catalogued("sketchpad"), None);
    assert_eq!(layered.catalogued("drawing"), None);
    assert!(layered.catalogued("notebook").is_some());

    layered.list(&["team"]);
    layered
        .session
        .wait_for("the listed repository's apps to return", |session| {
            let applications = &session.runtime.application_registry.applications;
            applications.contains_key("sketchpad") && applications.contains_key("drawing")
        });
    assert!(layered.registered("sketchpad").contains("user sketchpad"));
    assert_eq!(layered.catalogued("sketchpad"), Some(&sketchpad));
    assert_eq!(layered.catalogued("drawing"), Some(&drawing));

    layered.list(&[]);
    let answer = layered.update(USER_BUILD, &[], &["drawing", "sketchpad"]);
    assert_eq!(
        listed_ids(&answer),
        [("notebook".to_owned(), true)],
        "{answer}"
    );
    assert_eq!(kept_ids(&layered), ["notebook"]);
}

/// A built-in selection alone wakes idle outputs. Neither unreadable
/// decisions nor a package using the same id may change the source.
#[test]
fn built_in_effects_follow_selection_without_repository_decisions() {
    seeddesk_test_seal::seal_test!();
    use crate::desktop_protocol::{ActiveThemeHint, DesktopThemeOperation::*};
    let mut layered = Layered::attach(HeadlessSession::start(&[
        VirtualDisplay::new("Virtual-1", 1280, 800),
        VirtualDisplay::new("Virtual-2", 1440, 900),
    ]));
    let mut select =
        |hint: ActiveThemeHint,
         expected: Option<&[crate::desktop_protocol::DesktopThemeOperation]>| {
            let runtime = &mut layered.session.runtime;
            runtime.wayland.take_redraw_request();
            let changed = runtime
                .wayland
                .desktop_theme_access
                .as_ref()
                .map(|old| old.reference.as_str())
                != expected.map(|_| hint.reference.as_str());
            runtime.wayland.desktop_appearance.gpu_scene.theme_hint = Some(hint);
            runtime.forward_theme_access_change();
            if changed {
                assert!(matches!(
                    runtime.wayland.take_redraw_request(),
                    RedrawRequest::Everything
                ));
            }
            let snapshot = runtime.wayland.desktop_snapshot();
            assert_eq!(
                snapshot
                    .theme_access
                    .as_ref()
                    .map(|access| access.operations.as_slice()),
                expected
            );
        };
    let hint = |name: &str| ActiveThemeHint {
        reference: name.into(),
        ..Default::default()
    };
    select(hint("sailcloth"), Some(&[DeformWindows, ReadPointer]));
    select(hint("escapement"), Some(&[LinkControls]));
    // A world module of its own draws Tidepool's water: it asks the desktop
    // for nothing.
    select(hint("tidepool"), None);
    select(hint("original"), None);
    select(hint("kintsugi"), Some(&[DeformWindows, ReadPointer]));
    select(
        ActiveThemeHint {
            reduce_motion: true,
            ..hint("kintsugi")
        },
        None,
    );
    select(
        ActiveThemeHint {
            high_contrast: true,
            ..hint("sailcloth")
        },
        None,
    );
    for preview in [false, true] {
        select(
            ActiveThemeHint {
                commit: Some("a".repeat(40)),
                preview,
                ..hint("repository:demo:sailcloth")
            },
            None,
        );
    }
    layered.write_under_home(
        seeddesk_asset_approvals::theme_permissions::UNDER_HOME,
        b"malformed",
    );
    let runtime = &mut layered.session.runtime;
    runtime.maintain_repository_listing();
    runtime.wayland.desktop_appearance.gpu_scene.theme_hint = Some(hint("sci-fi"));
    assert!(runtime.active_desktop_theme_access().is_some());
    runtime.effects_disabled = true;
    assert!(runtime.active_desktop_theme_access().is_none());
}

#[test]
fn package_permissions_follow_the_live_preview_and_fail_closed_during_replacement() {
    seeddesk_test_seal::seal_test!();
    use seeddesk_asset_approvals::{
        capabilities::{
            ThemePermission::{LinkControls, ReadPointer, RunModule},
            ThemePermissions,
        },
        theme_permissions::{self, ThemeDecision, ThemeGrants, ThemeRequest, ThemeSource},
        RepositoryName,
    };
    use seeddesk_core::renderer_protocol::{ThemeBundlePermissions, ThemeBundleTrustMode};
    use seeddesk_ui::appearance::theme::repository::{
        preview_path, ThemePreview, CATALOGUE_SCHEMA,
    };

    let mut layered = Layered::attach(HeadlessSession::start(&[
        VirtualDisplay::new("Virtual-1", 1280, 800),
        VirtualDisplay::new("Virtual-2", 1440, 900),
    ]));
    let mut package = test_theme_package(&"1".repeat(40));
    package.request.as_mut().unwrap().link_controls = true;
    let hint = crate::desktop_protocol::ActiveThemeHint {
        reference: "repository:demo:neon".into(),
        commit: Some(package.commit.clone()),
        preview: true,
        ..Default::default()
    };
    let mode = |session: &HeadlessSession| {
        let runtime = &session.runtime;
        match hardware_outputs::theme_repository_listing(
            &runtime.user_applications.listing,
            runtime.repository_listing.watched(),
            Some(&hint),
        ) {
            ThemeRepositoryListing::Listed(_, _, grant) => grant,
            _ => None,
        }
    };
    let preview = |owner: &str| ThemePreview {
        schema: CATALOGUE_SCHEMA,
        owner: owner.into(),
        themes: vec![package.clone()],
        removed: vec![],
    };
    let owner = "a".repeat(32);
    let other = "b".repeat(32);
    let path = preview_path(&layered.session.runtime.application_session.home);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let publish = |preview: ThemePreview| {
        seeddesk_atomic_file::write(&path, preview.to_bytes().unwrap()).unwrap();
    };
    let decide = |layered: &Layered, owner: &str, granted: ThemePermissions| {
        let mut grants = ThemeGrants::default();
        grants
            .replace(ThemeDecision {
                request: ThemeRequest {
                    id: package.id.clone(),
                    source: ThemeSource::Preview {
                        repository: RepositoryName::parse("demo").unwrap(),
                        commit: package.commit.clone(),
                        sha256: package.request.as_ref().unwrap().source_sha256.clone(),
                        owner: owner.into(),
                    },
                    permissions: ThemePermissions([ReadPointer, RunModule, LinkControls].into()),
                },
                granted,
            })
            .unwrap();
        layered.write_under_home(theme_permissions::UNDER_HOME, &grants.to_bytes().unwrap());
    };
    let finish_read = |layered: &mut Layered| {
        layered
            .session
            .wait_for("the current package declarations", |session| {
                !session.runtime.repository_listing.theme_scan_pending()
            });
    };
    let all = ThemePermissions([RunModule, ReadPointer, LinkControls].into());
    layered.list(&["demo"]);
    decide(&layered, &owner, all.clone());
    publish(preview(&owner));
    layered
        .session
        .wait_for("the preview decision", |session| mode(session).is_some());
    let first = mode(&layered.session).unwrap();
    // The grant to link controls reaches the renderer too, for a module's chrome slots.
    assert_eq!(
        first.permissions(),
        ThemeBundlePermissions {
            run_module: true,
            read_pointer: true,
            link_controls: true,
            ..Default::default()
        }
    );
    let runtime = &mut layered.session.runtime;
    runtime.wayland.desktop_appearance.gpu_scene.theme_hint = Some(hint.clone());
    let access = runtime.active_desktop_theme_access().unwrap();
    assert_eq!(access.preview_owner.as_ref(), Some(&owner));
    use crate::desktop_protocol::DesktopThemeOperation::{
        LinkControls as Link, ReadPointer as Pointer,
    };
    assert_eq!(access.operations, [Link, Pointer]);
    runtime.forward_theme_access_change();
    let before = runtime.wayland.desktop_snapshot();
    assert!(before.theme_access.is_some());
    runtime.wayland.take_redraw_request();
    // Same bytes and path, but a different conversation. Stop the old
    // program on every output before the replacement has even been read.
    publish(preview(&other));
    runtime.adopt_repository_listing();
    assert!(runtime.active_desktop_theme_access().is_none());
    runtime.forward_theme_access_change();
    assert!(runtime.wayland.desktop_snapshot().theme_access.is_none());
    assert!(runtime
        .prepare_desktop_answer(&before, before.clone())
        .unwrap()
        .is_none());
    assert_eq!(
        runtime.wayland.take_redraw_request(),
        RedrawRequest::Everything
    );
    assert_eq!(mode(&layered.session), None);
    finish_read(&mut layered);
    assert_eq!(mode(&layered.session), None);
    decide(&layered, &other, all);
    layered.session.runtime.maintain_repository_listing();
    let second = mode(&layered.session).unwrap();
    let runtime = &mut layered.session.runtime;
    runtime.wayland.desktop_appearance.gpu_scene.theme_hint = Some(hint.clone());
    assert_eq!(
        runtime
            .active_desktop_theme_access()
            .unwrap()
            .preview_owner
            .as_ref(),
        Some(&other)
    );
    runtime.effects_disabled = true;
    assert!(runtime.active_desktop_theme_access().is_none());
    runtime.effects_disabled = false;
    assert_ne!(first, second);
    assert_eq!(first.permissions(), second.permissions());

    // A new request under the same owner must be reviewed again. Change
    // it while the previous read is outstanding, then restore the old one.
    publish(preview(&owner));
    layered.session.runtime.adopt_repository_listing();
    let mut changed = preview(&other);
    changed.themes[0].request.as_mut().unwrap().read_screen = true;
    publish(changed);
    layered.session.runtime.adopt_repository_listing();
    finish_read(&mut layered);
    assert_eq!(mode(&layered.session), None);
    publish(preview(&other));
    layered.session.wait_for("the original request", |session| {
        mode(session) == Some(second)
    });
    seeddesk_atomic_file::write(&path, b"broken").unwrap();
    layered
        .session
        .wait_for("invalid preview to withdraw permissions", |session| {
            mode(session).is_none() && !session.runtime.repository_listing.theme_scan_pending()
        });

    // An unlisted preview may keep an explicit pointer grant. No external
    // preview inherits permission to execute a module.
    layered.list(&[]);
    publish(preview(&other));
    layered
        .session
        .wait_for("the unlisted preview", |session| mode(session).is_some());
    let Some(ThemeBundleTrustMode::AssetRepoGranted { permissions, .. }) = mode(&layered.session)
    else {
        panic!("expected the unlisted preview decision")
    };
    // Linking controls is kept as granted, but runs nothing without the module.
    assert_eq!(
        permissions,
        ThemeBundlePermissions {
            read_pointer: true,
            link_controls: true,
            ..Default::default()
        }
    );
    decide(&layered, &other, ThemePermissions::default());
    layered.session.runtime.maintain_repository_listing();
    assert_eq!(mode(&layered.session), None);
}

/// Changes to the active theme's repository list entry or approval must redraw every display
/// (including idle ones) so the theme bundle is staged; unchanged or unrelated-repo edits owe no
/// redraw.
#[test]
fn a_changed_approval_of_the_active_theme_draws_every_display_again() {
    seeddesk_test_seal::seal_test!();
    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
    const OTHER: &str = "fedcba9876543210fedcba9876543210fedcba98";
    let mut layered = Layered::start();
    let hint = crate::desktop_protocol::ActiveThemeHint {
        reference: "repository:demo:neon".to_owned(),
        commit: Some(COMMIT.to_owned()),
        ..Default::default()
    };
    let record = |layered: &Layered, commit: &str, shown: bool| {
        let record = seeddesk_asset_approvals::ApprovedRepository::new(
            commit,
            seeddesk_asset_approvals::RiskLevel::IsolatedOffline,
            BTreeMap::new(),
            ["neon".to_owned()].into(),
            1,
        )
        .unwrap()
        .with_theme_modules(
            shown
                .then(|| ("neon".to_owned(), "ab".repeat(32)))
                .into_iter()
                .collect(),
        )
        .unwrap();
        let approvals = seeddesk_asset_approvals::Approvals {
            repositories: BTreeMap::from([(
                seeddesk_asset_approvals::RepositoryName::parse("demo").unwrap(),
                record,
            )]),
        };
        layered.write_theme_modules(&seeddesk_asset_approvals::theme_modules::render(
            &seeddesk_asset_approvals::ThemeModules::of(&approvals),
        ));
        layered.write_approvals(&seeddesk_asset_approvals::approvals::render(&approvals));
    };
    let redrawn = |layered: &mut Layered| {
        let runtime = &mut layered.session.runtime;
        runtime.wayland.desktop_appearance.gpu_scene.theme_hint = Some(hint.clone());
        runtime.wayland.take_redraw_request();
        runtime.adopt_repository_listing();
        let request = runtime.wayland.take_redraw_request();
        assert!(
            matches!(request, RedrawRequest::Everything | RedrawRequest::Nothing),
            "{request:?}"
        );
        request == RedrawRequest::Everything
    };
    let external = |commit| [("demo", "external", commit)];
    record(&layered, COMMIT, true);
    layered.list_v2(&external(None));
    redrawn(&mut layered);

    layered.list_v2(&external(Some(COMMIT)));
    assert!(redrawn(&mut layered));
    layered.list_v2(&external(Some(COMMIT)));
    assert!(!redrawn(&mut layered));
    layered.list_v2(&[
        ("demo", "external", Some(COMMIT)),
        ("other", "external", Some(COMMIT)),
    ]);
    assert!(!redrawn(&mut layered));
    layered.list_v2(&external(Some(OTHER)));
    assert!(redrawn(&mut layered));
    layered.list_v2(&external(Some(COMMIT)));
    assert!(redrawn(&mut layered));
    layered.list_v2(&external(None));
    assert!(redrawn(&mut layered));
    layered.list_v2(&external(Some(COMMIT)));
    assert!(redrawn(&mut layered));
    record(&layered, COMMIT, false);
    assert!(redrawn(&mut layered));
    record(&layered, COMMIT, true);
    assert!(redrawn(&mut layered));
    layered.write_approvals(b"not a record");
    assert!(redrawn(&mut layered));
    record(&layered, COMMIT, true);
    assert!(redrawn(&mut layered));
    layered.write_theme_modules(b"not a file of modules");
    assert!(redrawn(&mut layered));
    record(&layered, COMMIT, true);
    assert!(redrawn(&mut layered));
    layered.list_v2(&[]);
    assert!(redrawn(&mut layered));
    layered.list_v2(&external(Some(COMMIT)));
    assert!(redrawn(&mut layered));
    let home = layered.session.runtime.application_session.home.clone();
    seeddesk_atomic_file::write(
        home.join(".config/seeddesk/app-repositories.json"),
        "not a list",
    )
    .expect("write the list");
    assert!(redrawn(&mut layered));
    layered.list_v2(&external(Some(COMMIT)));
    assert!(redrawn(&mut layered));

    // A watch that failed takes the approval away, and arming it again with
    // the next read gives it back.
    let runtime = &mut layered.session.runtime;
    assert!(runtime.repository_listing.watched());
    let approved = |layered: &Layered| {
        let runtime = &layered.session.runtime;
        matches!(
            runtime.active_theme_listing(runtime.repository_listing.watched()),
            ThemeRepositoryListing::Listed(_, Some(_), _)
        )
    };
    runtime.repository_listing.watch = Some(RepositoryListWatch::unarmed(&home));
    assert!(!approved(&layered));
    assert!(redrawn(&mut layered));
    assert!(approved(&layered));
    // A watch that could not be made at all, the same.
    layered.session.runtime.repository_listing.watch = None;
    assert!(!approved(&layered));
    assert!(redrawn(&mut layered));
    assert!(approved(&layered));
    // So does one the loop could not be made to wake for: an ordinary file
    // is nothing it can wait on.
    let runtime = &mut layered.session.runtime;
    let file = fs::File::open(home.join(".config/seeddesk/app-repositories.json"))
        .expect("an ordinary file");
    wake_for(
        &runtime.loop_handle.clone(),
        &mut runtime.repository_listing,
        Ok(file.into()),
    );
    assert!(!approved(&layered));
    assert!(redrawn(&mut layered));
    assert!(approved(&layered));
}

/// Stopping a background half after unlisting its repository waits for any in-flight startup to
/// adopt its process first, then treats the broker-initiated stop as non-failing so it does not
/// count toward brief-exit backoff.
#[test]
fn a_background_half_of_a_repository_taken_off_the_list_ends_as_no_failure() {
    seeddesk_test_seal::seal_test!();
    let mut layered = Layered::start();
    layered.list(&[]);
    let runtime = &mut layered.session.runtime;
    runtime.adopt_repository_listing();
    let started = crate::clock::behaviour();
    let mut history = BackgroundHalfHistory::started(started);
    history.running = true;
    history.repository = Some("team".to_owned());
    runtime
        .background_halves
        .insert("sketchpad".to_owned(), history);
    let mut own = BackgroundHalfHistory::started(started);
    own.running = true;
    runtime
        .background_halves
        .insert("calculator".to_owned(), own);

    runtime.stop_withheld_background_halves();
    assert!(
        !runtime.background_halves["sketchpad"].stopping,
        "a half with no process yet is ended once it has one"
    );
    assert!(!runtime.background_halves["calculator"].stopping);

    runtime
        .background_halves
        .get_mut("sketchpad")
        .expect("the half")
        .stopping = true;
    assert!(runtime.background_half_ended("sketchpad", Some(ExitStatus::from_raw(9))));
    let ended = &runtime.background_halves["sketchpad"];
    assert!(!ended.running && !ended.stopping);
    assert_eq!(ended.brief_endings, 0);
    assert!(ended.abandoned.is_none());
    assert!(
        !runtime.background_half_ended("calculator", Some(ExitStatus::from_raw(9))),
        "a half of SeedDesk's own that ends is an ordinary ending"
    );
    assert_eq!(runtime.background_halves["calculator"].brief_endings, 1);
}

/// Replacing a background half due to HID hotplug skips brief-exit failure counting/backoff and
/// schedules an immediate restart with the current devices.
#[test]
fn a_background_half_replaced_for_its_hid_devices_ends_as_no_failure_and_starts_again() {
    seeddesk_test_seal::seal_test!();
    let mut layered = Layered::start();
    let runtime = &mut layered.session.runtime;
    let started = crate::clock::behaviour();
    let mut history = BackgroundHalfHistory::started(started);
    history.running = true;
    history.replacing = true;
    runtime
        .background_halves
        .insert("desk-driver".to_owned(), history);
    assert!(runtime.background_half_ended("desk-driver", Some(ExitStatus::from_raw(9))));
    let ended = &runtime.background_halves["desk-driver"];
    assert!(!ended.running && !ended.replacing && !ended.stopping);
    assert_eq!(ended.brief_endings, 0);
    assert!(ended.abandoned.is_none());
    assert!(
        ended.next_start().is_some(),
        "another is started, after the ordinary delay at most"
    );
}

impl Layered {
    /// Direct previews retain every standing application from a complete registry.
    fn start_with_canonical() -> Self {
        let mut layered = Self::start();
        let canonical = layered.session.stage_generation(Bundle {
            desktop: "canonical",
            applications: "built-in",
        });
        layered.session.select_canonical(&canonical);
        layered.session.press_reload();
        assert_eq!(
            layered.session.runtime.active_generation.candidate_id,
            canonical
        );
        layered
    }

    fn scoped_request(
        &self,
        applications: &[RepositoryApplication],
        removed: &[&str],
        expected: serde_json::Value,
        active: serde_json::Value,
    ) -> serde_json::Value {
        // A scoped preview carries only asset repository apps, and its
        // catalog names each one's repository.
        let applications = applications
            .iter()
            .cloned()
            .map(from_garden)
            .collect::<Vec<_>>();
        let (catalog, executables) =
            self.write_applications("scoped", PREVIEW_BUILD, &applications);
        serde_json::json!({
            "version": GENERATION_CONTROL_VERSION,
            "command": "activate_scoped_applications",
            "preview_id": PREVIEW_ID,
            "build_id": PREVIEW_BUILD,
            "catalogs": {PREVIEW_BUILD: catalog},
            "applications": executables,
            "removed": removed,
            "expected_user_applications": expected,
            "expected_active_generation": active,
        })
    }

    fn expected_hello(&self) -> serde_json::Value {
        match self.session.runtime.user_applications.entries.get("hello") {
            Some(entry) => {
                serde_json::json!({"hello": {"state":"installed", "build_id":entry.build_id, "build_inputs":entry.build_inputs}})
            }
            None => serde_json::json!({"hello": {"state":"absent"}}),
        }
    }

    fn active_tuple(&self) -> serde_json::Value {
        let active = &self.session.runtime.active_generation;
        serde_json::json!({"candidate_id":active.candidate_id, "build_id":active.build_id, "activation_token":active.activation_token})
    }

    #[track_caller]
    fn begin_exchange(
        &mut self,
        request: serde_json::Value,
    ) -> super::helpers::PendingControlExchange {
        let uid = self.session.runtime.application_session.uid;
        self.session
            .begin_control_exchange(&self.control, &request, &[], uid)
            .unwrap()
    }

    #[track_caller]
    fn finish_exchange(
        &mut self,
        pending: super::helpers::PendingControlExchange,
    ) -> serde_json::Value {
        self.session.finish_control_exchange(pending).unwrap()
    }

    #[track_caller]
    fn hold_scoped(
        &mut self,
        request: serde_json::Value,
    ) -> super::helpers::PendingControlExchange {
        self.session.runtime.application_registry_commit_held = true;
        let pending = self.begin_exchange(request);
        self.session.wait_for(
            "scoped snapshot prepared at the commit barrier",
            |session| session.runtime.application_registry_prepared.is_some(),
        );
        pending
    }
}

#[test]
fn scoped_repository_previews_select_new_launches_and_preserve_every_persistent_source() {
    seeddesk_test_seal::seal_test!();
    let mut layered = Layered::start_with_canonical();
    assert_eq!(
        layered.update(
            USER_BUILD,
            &[
                application("hello", "Hello Installed"),
                application("sketchpad", "Sketchpad")
            ],
            &[]
        )["status"],
        "user_applications"
    );
    let kept = layered.kept();
    let running = layered.launch_from_the_menu("Hello Installed");
    layered.session.keep_launch_running(&running);
    let old_bytes = fs::read(&running.executable).unwrap();
    let mut running_window = layered.session.connect_launch(&running);
    running_window.create_window(&mut layered.session, "Running Hello", (640, 480), None);
    let window = layered.session.window_id("Running Hello");
    let unchanged_inode = fs::metadata(
        &layered
            .session
            .runtime
            .application_registry
            .user_layer
            .executables["sketchpad"],
    )
    .unwrap()
    .ino();
    let persistent_inode = fs::metadata(
        &layered
            .session
            .runtime
            .application_registry
            .user_layer
            .executables["hello"],
    )
    .unwrap()
    .ino();
    let mut hello = application("hello", "Hello Preview");
    hello.repository = Some("garden".to_owned());
    hello.open_path = true;
    hello.open_types = vec!["text/plain".to_owned()];
    let request = layered.scoped_request(
        &[hello.clone()],
        &[],
        layered.expected_hello(),
        serde_json::Value::Null,
    );
    let answer = layered.exchange(request);
    assert_eq!(answer["status"], "activated", "{answer}");
    assert_eq!(layered.catalogued("hello"), Some(&hello));
    assert!(layered.registered("hello").contains("scoped hello"));
    let launched = layered.launch_from_the_menu("Hello Preview");
    assert!(bytes_of(&launched.executable).contains("scoped hello"));
    assert_eq!(
        layered.session.runtime.application_registry.applications["hello"]
            .build_id
            .as_deref(),
        Some(PREVIEW_BUILD)
    );
    assert_eq!(layered.kept(), kept);
    assert_eq!(
        fs::read(&running.executable).unwrap(),
        old_bytes,
        "the running launch retains R0"
    );
    layered.session.roundtrip(&mut running_window);
    assert_eq!(layered.session.window_id("Running Hello"), window);
    assert_eq!(
        fs::metadata(
            &layered
                .session
                .runtime
                .application_registry
                .user_layer
                .executables["hello"]
        )
        .unwrap()
        .ino(),
        persistent_inode
    );
    assert_eq!(
        fs::metadata(
            &layered
                .session
                .runtime
                .application_registry
                .user_layer
                .executables["sketchpad"]
        )
        .unwrap()
        .ino(),
        unchanged_inode
    );
    let listed = layered.listed();
    assert_eq!(
        listed_ids(&listed),
        [("hello".to_owned(), false), ("sketchpad".to_owned(), true)]
    );
    assert_eq!(listed["applications"][0]["build_id"], USER_BUILD);
    assert_eq!(listed["applications"][0]["preview_suppressed"], true);
    assert_eq!(listed["applications"][1]["preview_suppressed"], false);
    let token = layered
        .session
        .runtime
        .active_generation
        .activation_token
        .clone();
    assert_eq!(
        layered.update(
            NEWER_USER_BUILD,
            &[application("unrelated", "Unrelated")],
            &[]
        )["status"],
        "user_applications"
    );
    assert_eq!(
        layered.session.runtime.active_generation.activation_token,
        token
    );
    assert!(layered.registered("hello").contains("scoped hello"));

    // Both catalogs are held to their own build in the same scoped transaction.
    let (own_catalog, own) = layered.write_applications(
        "own-preview",
        "own-build",
        &[application("calculator", "Preview Calculator")],
    );
    let mut request = layered.scoped_request(
        &[hello],
        &[],
        layered.expected_hello(),
        serde_json::Value::Null,
    );
    request["catalogs"]["own-build"] = serde_json::json!(own_catalog);
    request["applications"]["calculator"] = serde_json::json!(own["calculator"]);
    let answer = layered.exchange(request);
    assert_eq!(answer["status"], "activated", "{answer}");
    assert_ne!(
        layered.session.runtime.active_generation.activation_token,
        token
    );
    assert_eq!(
        layered.session.runtime.application_registry.applications["calculator"]
            .build_id
            .as_deref(),
        Some("own-build")
    );
    // Installing a later build of the previewed app takes the preview's
    // place: an app a preview brought from a repository is none of
    // SeedDesk's own.
    assert_eq!(
        layered.update(
            NEWER_USER_BUILD,
            &[application("hello", "Hello Later Installed")],
            &[]
        )["status"],
        "user_applications"
    );
    assert!(layered
        .session
        .runtime
        .repository_preview_suppression
        .is_empty());
    assert!(layered.registered("hello").contains("user hello"));

    let request = layered.scoped_request(
        &[],
        &["hello"],
        layered.expected_hello(),
        serde_json::Value::Null,
    );
    let answer = layered.exchange(request);
    assert_eq!(answer["status"], "activated", "{answer}");
    assert!(layered.catalogued("hello").is_none());
    assert!(!layered
        .session
        .runtime
        .application_registry
        .applications
        .contains_key("hello"));
    assert!(layered
        .session
        .runtime
        .application_registry
        .user_layer
        .executables
        .contains_key("hello"));
    assert_eq!(fs::read(&running.executable).unwrap(), old_bytes);
    layered.session.roundtrip(&mut running_window);
    assert_eq!(layered.session.window_id("Running Hello"), window);
    running_window.disconnect(&mut layered.session);
    layered.session.finish_launch(&running);
    assert!(
        !running.executable.exists(),
        "the retired registry is reclaimed once its running launch ends"
    );
    let kept = layered.kept();
    layered.session.press_reload();
    assert!(layered
        .session
        .runtime
        .repository_preview_suppression
        .is_empty());
    assert!(layered.registered("hello").contains("user hello"));
    assert_eq!(layered.kept(), kept);
    let request = layered.scoped_request(
        &[],
        &["hello"],
        layered.expected_hello(),
        serde_json::Value::Null,
    );
    let answer = layered.exchange(request);
    assert_eq!(answer["status"], "activated", "{answer}");
    let layered = layered.restart();
    assert!(layered
        .session
        .runtime
        .repository_preview_suppression
        .is_empty());
    assert!(layered.registered("hello").contains("user hello"));
    assert_eq!(layered.kept(), kept);
}

#[test]
fn a_scoped_overlay_fences_the_exact_activation_even_when_candidate_and_build_repeat() {
    seeddesk_test_seal::seal_test!();
    let mut layered = Layered::start();
    layered.update(USER_BUILD, &[application("hello", "Hello Installed")], &[]);
    let first = layered.session.stage_generation(Bundle {
        desktop: "preview-a",
        applications: "apps-a",
    });
    let second = layered.session.stage_generation(Bundle {
        desktop: "preview-b",
        applications: "apps-b",
    });
    let canonical = layered.session.stage_generation(Bundle {
        desktop: "canonical",
        applications: "built-in",
    });
    layered.session.select_canonical(&canonical);
    for intervening in ["other", "same", "reload"] {
        assert_eq!(
            layered.session.activate_bundle(&first)["status"],
            "activated"
        );
        let tuple = layered.active_tuple();
        let request = layered.scoped_request(
            &[application("hello", "Hello Preview")],
            &[],
            layered.expected_hello(),
            tuple,
        );
        match intervening {
            "other" => {
                assert_eq!(
                    layered.session.activate_bundle(&second)["status"],
                    "activated"
                );
            }
            "same" => {
                assert_eq!(
                    layered.session.activate_bundle(&first)["status"],
                    "activated"
                );
            }
            _ => layered.session.press_reload(),
        }
        let before = standing(&layered);
        let active = layered.active_tuple();
        let answer = layered.exchange(request);
        assert_refused(
            &layered,
            &before,
            intervening,
            "another preview or a reload replaced the desktop",
            &answer,
        );
        assert_eq!(answer["reason"], "This version's preview could not finish: another preview or a reload replaced the desktop before this chat's apps were applied. Press Try this version again to show it.");
        assert_eq!(layered.active_tuple(), active);
        assert_eq!(
            layered.session.confirm_active(
                active["candidate_id"].as_str().unwrap(),
                active["activation_token"].as_str().unwrap()
            )["status"],
            "confirmed"
        );
        assert!(layered
            .session
            .runtime
            .repository_preview_suppression
            .is_empty());
    }
    assert_eq!(
        layered.session.activate_bundle(&first)["status"],
        "activated"
    );
    let request = layered.scoped_request(
        &[application("hello", "Hello Preview")],
        &[],
        layered.expected_hello(),
        layered.active_tuple(),
    );
    let answer = layered.exchange(request);
    assert_eq!(answer["status"], "activated", "{answer}");
    assert!(layered.registered("hello").contains("scoped hello"));
}

#[test]
fn scoped_refusals_and_prepared_request_cancellation_do_not_leak_registry_or_tokens() {
    seeddesk_test_seal::seal_test!();
    let mut layered = Layered::start_with_canonical();
    layered.update(
        USER_BUILD,
        &[
            application("hello", "Hello Installed"),
            application("other", "Occupied"),
        ],
        &[],
    );
    let before = standing(&layered);
    let active = layered.active_tuple();
    let suppressed = layered
        .session
        .runtime
        .repository_preview_suppression
        .clone();
    for (case, app, expected, reason) in [
        (
            "absent identity with unexpected data",
            application("hello", "Hello Preview"),
            serde_json::json!({"hello":{"state":"absent","build_id":"extra"}}),
            "unknown field",
        ),
        (
            "independent identity",
            application("hello", "Hello Preview"),
            serde_json::json!({"hello":{"state":"installed","build_id":"independent","build_inputs":null}}),
            "installed identity",
        ),
        (
            "title conflict",
            application("hello", "Occupied"),
            layered.expected_hello(),
            "hides scoped preview",
        ),
        (
            "out of scope",
            application("hello", "Hello Preview"),
            serde_json::json!({"stray":{"state":"absent"}}),
            "outside the changed",
        ),
    ] {
        let request = layered.scoped_request(&[app], &[], expected, serde_json::Value::Null);
        let answer = layered.exchange(request);
        assert_refused(&layered, &before, case, reason, &answer);
        assert_eq!(layered.active_tuple(), active);
        assert_eq!(
            layered.session.runtime.repository_preview_suppression,
            suppressed
        );
    }
    let static_id = layered
        .session
        .runtime
        .wayland
        .desktop
        .manifest
        .applications[0]
        .id
        .clone();
    let request = layered.scoped_request(
        &[application(&static_id, "Static Preview")],
        &[],
        serde_json::json!({static_id:{"state":"absent"}}),
        serde_json::Value::Null,
    );
    let answer = layered.exchange(request);
    assert_refused(
        &layered,
        &before,
        "static desktop ID",
        "owned by the desktop",
        &answer,
    );

    for mode in [
        "late identity",
        "late activation",
        "catalog unavailable",
        "cancel",
        "supersede",
    ] {
        let request = layered.scoped_request(
            &[application("hello", "Hello Preview")],
            &[],
            layered.expected_hello(),
            layered.active_tuple(),
        );
        let before = standing(&layered);
        let active = layered.active_tuple();
        let pending = layered.hold_scoped(request);
        match mode {
            "late identity" => {
                layered
                    .session
                    .runtime
                    .user_applications
                    .entries
                    .get_mut("hello")
                    .unwrap()
                    .build_id = NEWER_USER_BUILD.to_owned()
            }
            "late activation" => {
                layered.session.runtime.active_generation.activation_token =
                    Uuid::new_v4().to_string()
            }
            "catalog unavailable" => {
                // Hold the ready result at its real commit boundary and let
                // the catalog transaction observe an unavailable desktop.
                layered.session.runtime.wayland.desktop_error =
                    Some("injected unavailable desktop".to_owned());
                let prepared = layered
                    .session
                    .runtime
                    .application_registry_prepared
                    .take()
                    .unwrap();
                layered
                    .session
                    .runtime
                    .finish_application_registry_preparation(prepared);
                layered.session.runtime.wayland.desktop_error = None;
            }
            "cancel" => {
                if let PendingApplicationRegistryChange::DirectPreview {
                    response: Some(response),
                    ..
                } = &layered
                    .session
                    .runtime
                    .application_registry_preparing
                    .as_ref()
                    .unwrap()
                    .request
                {
                    response.lifecycle.store(
                        CONTROL_RELOAD_CANCELLED,
                        std::sync::atomic::Ordering::Release,
                    );
                } else {
                    panic!("a direct request is prepared");
                }
                // The transport finishes through the same timeout/cancellation
                // path; discard its connection rather than wait for a reply.
                pending.end_client();
            }
            "supersede" => {
                let generation = layered.session.stage_generation(Bundle {
                    desktop: "superseding",
                    applications: "other-apps",
                });
                layered
                    .session
                    .runtime
                    .arm_generation_reload(GenerationTarget::Candidate(generation), None);
            }
            _ => unreachable!(),
        }
        layered.session.runtime.application_registry_commit_held = false;
        if mode == "cancel" {
            // The worker's cancellation observes the lifecycle at its own
            // bounded boundary; it is reaped before the test leaves.
            pending.discard(&mut layered.session);
        } else {
            let answer = layered.finish_exchange(pending);
            assert_eq!(answer["status"], "rejected", "{mode}: {answer}");
        }
        if mode != "supersede" {
            assert_eq!(standing(&layered), before, "{mode}");
        }
        if mode != "late activation" && mode != "supersede" {
            assert_eq!(layered.active_tuple(), active);
        }
        assert!(layered
            .session
            .runtime
            .repository_preview_suppression
            .is_empty());
        if mode == "late identity" {
            layered
                .session
                .runtime
                .user_applications
                .entries
                .get_mut("hello")
                .unwrap()
                .build_id = USER_BUILD.to_owned();
        }
    }
}

#[test]
fn later_layer_commit_and_generation_only_preview_end_the_affected_scoped_token() {
    seeddesk_test_seal::seal_test!();
    let mut layered = Layered::start_with_canonical();
    layered.update(USER_BUILD, &[application("hello", "Hello Installed")], &[]);
    let preview = layered.scoped_request(
        &[application("hello", "Hello Preview")],
        &[],
        layered.expected_hello(),
        serde_json::Value::Null,
    );
    let answer = layered.exchange(preview);
    assert_eq!(answer["status"], "activated", "{answer}");
    let token = layered
        .session
        .runtime
        .active_generation
        .activation_token
        .clone();
    let (catalog, applications) = layered.write_applications(
        "generation-only",
        PREVIEW_BUILD,
        &[from_garden(application("hello", "Hello Generation"))],
    );
    let answer = layered.exchange(serde_json::json!({"version":GENERATION_CONTROL_VERSION,"command":"activate_applications","preview_id":PREVIEW_ID,"build_id":PREVIEW_BUILD,"catalog":catalog,"applications":applications,"removed":[]}));
    assert_eq!(answer["status"], "activated", "{answer}");
    assert!(layered.registered("hello").contains("user hello"));
    assert!(layered
        .session
        .runtime
        .repository_preview_suppression
        .is_empty());
    assert_ne!(
        layered.session.runtime.active_generation.activation_token,
        token
    );

    let preview = layered.scoped_request(
        &[application("hello", "Hello Preview")],
        &[],
        layered.expected_hello(),
        serde_json::Value::Null,
    );
    let answer = layered.exchange(preview);
    assert_eq!(answer["status"], "activated", "{answer}");
    let token = layered
        .session
        .runtime
        .active_generation
        .activation_token
        .clone();
    // The version's final rename cannot replace a directory. Preparation
    // remains valid; this fails precisely after the registry commit.
    let kept = layered
        .session
        .directory()
        .join(USER_APPLICATION_STORE)
        .join("layer.json");
    fs::remove_file(&kept).unwrap();
    fs::create_dir(&kept).unwrap();
    let answer = layered.update(
        NEWER_USER_BUILD,
        &[application("hello", "Hello Later")],
        &[],
    );
    assert_eq!(answer["status"], "rejected", "{answer}");
    assert!(answer["reason"]
        .as_str()
        .unwrap()
        .contains("could not be kept"));
    assert!(layered
        .session
        .runtime
        .repository_preview_suppression
        .is_empty());
    assert_ne!(
        layered.session.runtime.active_generation.activation_token,
        token
    );
    assert_eq!(
        layered.session.runtime.application_registry.applications["hello"]
            .build_id
            .as_deref(),
        Some(NEWER_USER_BUILD)
    );
    assert_eq!(
        layered.session.runtime.user_applications.entries["hello"].build_id,
        NEWER_USER_BUILD
    );
}

#[test]
fn scoped_removal_tombstones_share_the_existing_capacity_and_failed_probes_keep_the_map() {
    seeddesk_test_seal::seal_test!();
    let mut layered = Layered::start_with_canonical();
    layered.update(USER_BUILD, &[application("hello", "Hello Installed")], &[]);
    // These absent tombstones represent completed removals from earlier
    // previews. Capacity applies to the entire standing map, not just input.
    let expected: super::super::generation_control::ExpectedUserApplication =
        serde_json::from_value(serde_json::json!({"state":"absent"})).unwrap();
    for index in 0..MAX_REPOSITORY_APPLICATIONS {
        layered
            .session
            .runtime
            .repository_preview_suppression
            .insert(format!("removed-{index}"), expected.clone());
    }
    let before = standing(&layered);
    let map = layered
        .session
        .runtime
        .repository_preview_suppression
        .clone();
    let request = layered.scoped_request(
        &[application("hello", "Hello Preview")],
        &[],
        layered.expected_hello(),
        serde_json::Value::Null,
    );
    let answer = layered.exchange(request);
    assert_refused(
        &layered,
        &before,
        "accumulated capacity",
        "too many scoped",
        &answer,
    );
    assert_eq!(layered.session.runtime.repository_preview_suppression, map);
    layered
        .session
        .runtime
        .repository_preview_suppression
        .clear();
    let request = layered.scoped_request(
        &[application("hello", "Hello Preview")],
        &[],
        layered.expected_hello(),
        serde_json::Value::Null,
    );
    let path = request["applications"]["hello"].as_str().unwrap();
    seeddesk_atomic_file::write(path, program("wrong-build", "wrong executable")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    let answer = layered.exchange(request);
    assert_refused(
        &layered,
        &before,
        "failed executable probe",
        "wrong-build",
        &answer,
    );
    assert!(layered
        .session
        .runtime
        .repository_preview_suppression
        .is_empty());
    let request = layered.scoped_request(
        &[application("new-app", "New App")],
        &[],
        serde_json::json!({"new-app":{"state":"absent"}}),
        serde_json::Value::Null,
    );
    let answer = layered.exchange(request);
    assert_eq!(answer["status"], "activated", "{answer}");
    assert!(layered
        .session
        .runtime
        .repository_preview_suppression
        .contains_key("new-app"));
    assert!(layered.registered("new-app").contains("scoped new-app"));
}

#[test]
fn an_empty_registry_preview_claims_a_token_without_replacing_apps_or_clients() {
    seeddesk_test_seal::seal_test!();
    let mut layered = Layered::start();
    layered
        .session
        .reload_canonical_generation("canonical", "built-in");
    let running = layered.launch_from_the_menu("Calculator");
    let mut calculator = layered.session.connect_launch(&running);
    calculator.create_window(&mut layered.session, "Marker Calculator", (400, 500), None);
    let window = layered.session.window_id("Marker Calculator");
    let generation = layered.session.generation_process_id();
    let catalog_before = serde_json::to_value(&layered.session.runtime.repository_catalog).unwrap();
    let executables_before = layered
        .session
        .runtime
        .application_registry
        .applications
        .iter()
        .map(|(id, app)| (id.clone(), app.executable.clone()))
        .collect::<BTreeMap<_, _>>();
    let (catalog, applications) = layered.write_applications("marker", PREVIEW_BUILD, &[]);
    let answer = layered.exchange(serde_json::json!({"version": GENERATION_CONTROL_VERSION, "command": "activate_applications", "preview_id": PREVIEW_ID, "build_id": PREVIEW_BUILD, "catalog": catalog, "applications": applications, "removed": []}));
    assert_eq!(answer["status"], "activated", "{answer}");
    let token = answer["activation_token"].as_str().unwrap();
    assert_eq!(
        layered.session.confirm_active(PREVIEW_ID, token)["status"],
        "confirmed"
    );
    assert_eq!(layered.session.generation_process_id(), generation);
    assert_eq!(layered.session.window_id("Marker Calculator"), window);
    assert_eq!(
        serde_json::to_value(&layered.session.runtime.repository_catalog).unwrap(),
        catalog_before
    );
    let executables_after = layered
        .session
        .runtime
        .application_registry
        .applications
        .iter()
        .map(|(id, app)| (id.clone(), app.executable.clone()))
        .collect::<BTreeMap<_, _>>();
    assert_eq!(executables_after, executables_before);
    layered.session.press_reload();
    assert_ne!(
        layered.session.confirm_active(PREVIEW_ID, token)["status"],
        "confirmed"
    );
    assert_eq!(layered.session.window_id("Marker Calculator"), window);
}

/// External apps keep MIME Open With capability but drop all extensions (type-only) and never strip
/// built-in claims, while CoDev apps take them over.
/// Toggling external/co_dev in app-repositories.json re-lays claims live via the list watch without
/// restarting the generation, and persists across restarts.
#[test]
fn external_repository_apps_preserve_builtin_claims_and_follow_trust_changes() {
    seeddesk_test_seal::seal_test!();
    let mut layered = Layered::attach(HeadlessSession::start_with(
        HeadlessStart::new(&[VirtualDisplay::new("Virtual-1", 1280, 800)])
            .application(StandIn::repository("calculator", "Calculator", (400, 500)))
            .application(
                StandIn::repository("text-editor", "Text Editor", (700, 500))
                    .opening(&["text/plain"], &["txt"]),
            )
            .application(
                StandIn::repository("picture-viewer", "Picture Viewer", (800, 600))
                    .opening(&["image/png"], &["pic"]),
            )
            .capture_logs(),
    ));
    let approved = "0123456789abcdef0123456789abcdef01234567";
    layered.list_v2(&[
        ("community", "external", Some(approved)),
        ("mine", "co_dev", None),
    ]);
    layered.approve(
        "community",
        approved,
        &[("ext-pad", ApprovedAppCapabilities::default())],
    );

    let mut ext_pad = from("community", opening("ext-pad", "Ext Pad", &["text/plain"]));
    ext_pad.open_extensions = vec!["txt".to_owned(), "customfmt".to_owned()];

    let mut codev_viewer = from("mine", opening("my-viewer", "My Viewer", &["image/png"]));
    codev_viewer.open_extensions = vec!["pic".to_owned()];

    let answer = layered.update(approved, &[ext_pad, codev_viewer], &[]);
    assert_eq!(answer["status"], "user_applications", "{answer}");
    assert_eq!(
        listed_ids(&answer),
        [("ext-pad".to_owned(), true), ("my-viewer".to_owned(), true)]
    );
    validate_repository_catalog(&layered.session.runtime.repository_catalog)
        .expect("catalog with External and CoDev apps is valid");

    let editor = layered.catalogued("text-editor").expect("text-editor");
    assert_eq!(editor.open_types, ["text/plain"]);
    assert_eq!(editor.open_extensions, ["txt"]);
    let laid_ext = layered.catalogued("ext-pad").expect("ext-pad");
    assert!(laid_ext.open_path);
    assert!(laid_ext.open_types.is_empty(), "{laid_ext:?}");
    assert!(laid_ext.open_extensions.is_empty(), "{laid_ext:?}");

    let viewer = layered
        .catalogued("picture-viewer")
        .expect("picture-viewer");
    assert!(viewer.open_types.is_empty(), "{viewer:?}");
    assert!(viewer.open_extensions.is_empty(), "{viewer:?}");
    let laid_codev = layered.catalogued("my-viewer").expect("my-viewer");
    assert_eq!(laid_codev.open_types, ["image/png"]);
    assert_eq!(laid_codev.open_extensions, ["pic"]);

    let launched = layered.launch_from_the_menu("Ext Pad");
    assert!(bytes_of(&launched.executable).contains("user ext-pad"));

    let generation = layered.session.generation_process_id();

    layered.list_v2(&[("community", "co_dev", None), ("mine", "co_dev", None)]);
    layered.session.wait_for(
        "toggling community to CoDev to hand text/plain to ext-pad",
        |session| {
            session
                .runtime
                .repository_catalog
                .applications
                .iter()
                .find(|application| application.id == "text-editor")
                .is_some_and(|editor| editor.open_types.is_empty())
        },
    );
    validate_repository_catalog(&layered.session.runtime.repository_catalog)
        .expect("catalog after External -> CoDev toggle is valid");
    assert_eq!(
        layered.session.generation_process_id(),
        generation,
        "toggling repository trust mode must not replace the generation"
    );
    let editor = layered.catalogued("text-editor").expect("text-editor");
    assert!(editor.open_types.is_empty(), "{editor:?}");
    assert!(editor.open_extensions.is_empty(), "{editor:?}");
    let laid_ext = layered.catalogued("ext-pad").expect("ext-pad");
    assert_eq!(laid_ext.open_types, ["text/plain"]);
    assert_eq!(laid_ext.open_extensions, ["txt", "customfmt"]);

    layered.list_v2(&[
        ("community", "external", Some(approved)),
        ("mine", "co_dev", None),
    ]);
    layered.session.wait_for(
        "toggling community back to External to restore text-editor claims",
        |session| {
            session
                .runtime
                .repository_catalog
                .applications
                .iter()
                .find(|application| application.id == "text-editor")
                .is_some_and(|editor| editor.open_types == ["text/plain"])
        },
    );
    validate_repository_catalog(&layered.session.runtime.repository_catalog)
        .expect("catalog after CoDev -> External toggle is valid");
    let editor = layered.catalogued("text-editor").expect("text-editor");
    assert_eq!(editor.open_types, ["text/plain"]);
    assert_eq!(editor.open_extensions, ["txt"]);
    let laid_ext = layered.catalogued("ext-pad").expect("ext-pad");
    assert!(laid_ext.open_types.is_empty(), "{laid_ext:?}");
    assert!(laid_ext.open_extensions.is_empty(), "{laid_ext:?}");

    let layered = layered.restart();
    validate_repository_catalog(&layered.session.runtime.repository_catalog)
        .expect("catalog after restart is valid");
    let editor = layered.catalogued("text-editor").expect("text-editor");
    assert_eq!(editor.open_types, ["text/plain"]);
    assert_eq!(editor.open_extensions, ["txt"]);
    let laid_ext = layered.catalogued("ext-pad").expect("ext-pad");
    assert!(laid_ext.open_types.is_empty(), "{laid_ext:?}");
    assert!(laid_ext.open_extensions.is_empty(), "{laid_ext:?}");
    let viewer = layered
        .catalogued("picture-viewer")
        .expect("picture-viewer");
    assert!(viewer.open_types.is_empty(), "{viewer:?}");
    assert!(viewer.open_extensions.is_empty(), "{viewer:?}");
}

/// Sandboxed apps receive a user file only on a desktop launch backed by the user's own foreground
/// input; launches with no input, in the background, or requested by an app are refused pre-start
/// regardless of path.
#[test]
fn a_sandboxed_app_is_given_a_file_only_when_the_person_chose_it() {
    seeddesk_test_seal::seal_test!();
    let mut layered = Layered::start();
    layered.list_v2(&[("mine", "co_dev", None)]);
    let viewer = from("mine", opening("my-viewer", "My Viewer", &["image/png"]));
    let answer = layered.update(USER_BUILD, std::slice::from_ref(&viewer), &[]);
    assert_eq!(
        listed_ids(&answer),
        [("my-viewer".to_owned(), true)],
        "{answer}"
    );
    let launch = |layered: &mut Layered, source: LaunchActivationSource, person_input: bool| {
        layered.session.runtime.spawn_application_with_executable(
            "my-viewer".into(),
            LaunchPlacement {
                rectangle: Rect {
                    x: 0,
                    y: 0,
                    width: 640,
                    height: 480,
                },
                size: crate::desktop_protocol::LaunchSize::Desktop,
                desktop_initiated: false,
                person_input,
            },
            BTreeMap::from([(
                crate::desktop_protocol::REPOSITORY_APP_OPEN_PATH_PARAMETER.to_owned(),
                b"/home/someone/picture.png".to_vec(),
            )]),
            LaunchActivationTarget::RegisteredApplication,
            source,
            0,
            Default::default(),
            false,
            false,
            None,
            None,
            Vec::new(),
        )
    };
    let before = layered.session.launches().len();
    for (source, person_input) in [
        (LaunchActivationSource::Background, false),
        (LaunchActivationSource::Desktop, false),
        (
            LaunchActivationSource::DesktopServiceRequest { request: 7 },
            false,
        ),
    ] {
        let error = launch(&mut layered, source.clone(), person_input)
            .expect_err("a path nobody chose is refused");
        assert!(
            format!("{error:#}").contains("only when you choose it yourself"),
            "{source:?}: {error:#}"
        );
    }
    assert_eq!(layered.session.launches().len(), before);

    launch(&mut layered, LaunchActivationSource::Desktop, true)
        .expect("the person's own choice opens the file");
    assert_eq!(layered.session.launches().len(), before + 1);
    let started = layered.session.launches()[before]
        .started()
        .expect("the launch started");
    assert!(
        started
            .arguments
            .iter()
            .any(|argument| argument == "/home/someone/picture.png"),
        "{:?}",
        started.arguments
    );
}

/// A sandboxed caller can open a file in a sandboxed app only via an unsandboxed chooser's window
/// token that was never handed to a launched process.
/// Re-presented handed tokens, tokenless requests, and broker-confined launches are rejected even
/// with fresh input.
#[test]
fn a_sandboxed_callers_file_reaches_a_sandboxed_app_only_through_the_choosers_confirmation() {
    seeddesk_test_seal::seal_test!();
    const NOTES: &str = "Notes chooser";
    let mut layered = Layered::start();
    layered.list_v2(&[("mine", "co_dev", None)]);
    let viewer = from("mine", opening("my-viewer", "My Viewer", &["image/png"]));
    let answer = layered.update(USER_BUILD, std::slice::from_ref(&viewer), &[]);
    assert_eq!(
        listed_ids(&answer),
        [("my-viewer".to_owned(), true)],
        "{answer}"
    );
    let mut notes = layered
        .session
        .connect_as(super::probe::ProbeIdentity::new("notes", 900));
    let notes_window = notes.create_window(&mut layered.session, NOTES, (480, 360), None);
    let notes_id = layered.session.window_id(NOTES);
    let notes_instance = DesktopApplicationInstance::Launch { serial: 900 };
    let press = |layered: &mut Layered, notes: &mut super::probe::Probe| {
        layered.session.raise(NOTES);
        layered.session.click(super::probe::middle(
            layered.session.client_rectangle(notes_id),
        ));
        layered.session.roundtrip(notes);
        notes.last_press().expect("the press reached Notes")
    };
    let mut next_request = 70;
    let mut request_launch = |layered: &mut Layered,
                              instance: DesktopApplicationInstance,
                              confined_caller: bool,
                              token: Option<&str>,
                              path: &str|
     -> Result<Option<String>> {
        next_request += 1;
        let request = next_request;
        let (_caller, broker) = UnixStream::pair().unwrap();
        broker.set_nonblocking(true).unwrap();
        layered
            .session
            .runtime
            .desktop_service_requests
            .push(PendingDesktopServiceRequest {
                ending_watch: None,
                request,
                lifetime: DesktopServiceLifetime::Pending,
                subscription_needs_restore: false,
                application_id: "notes".into(),
                application_instance: instance,
                active_desktop: false,
                transport_retired: false,
                helper_process: DesktopApplicationInstance::Process {
                    pid: std::process::id(),
                    start_ticks: seeddesk_core::login_session::process_start_ticks(
                        std::process::id(),
                    )
                    .expect("the fixture's socket peer is alive"),
                },
                confined_caller,
                subject: None,
                connection: crate::socket_end::EndOnDrop::new(OwnedFd::from(broker)),
                descriptor: None,
            });
        let source = match token {
            Some(token) => LaunchActivationSource::DesktopServiceRequestWithToken {
                request,
                token: token.into(),
            },
            None => LaunchActivationSource::DesktopServiceRequest { request },
        };
        let before = layered.session.launches().len();
        let launched = layered.session.runtime.spawn_application_with_executable(
            "my-viewer".into(),
            LaunchPlacement {
                rectangle: Rect {
                    x: 0,
                    y: 0,
                    width: 640,
                    height: 480,
                },
                size: crate::desktop_protocol::LaunchSize::Desktop,
                desktop_initiated: false,
                person_input: false,
            },
            BTreeMap::from([(
                crate::desktop_protocol::REPOSITORY_APP_OPEN_PATH_PARAMETER.to_owned(),
                path.as_bytes().to_vec(),
            )]),
            LaunchActivationTarget::RegisteredApplication,
            source,
            0,
            Default::default(),
            false,
            false,
            None,
            None,
            Vec::new(),
        );
        layered
            .session
            .runtime
            .desktop_service_requests
            .retain(|pending| pending.request != request);
        launched?;
        Ok(layered.session.launches()[before..]
            .iter()
            .find_map(HeadlessLaunch::started)
            .expect("the accepted launch was recorded")
            .activation_token
            .clone())
    };
    let refused = |outcome: Result<Option<String>>, case: &str| {
        let error = outcome.expect_err(case);
        assert!(
            format!("{error:#}").contains("only when you choose it yourself"),
            "{case}: {error:#}"
        );
    };

    let first_press = press(&mut layered, &mut notes);
    let token = notes.activation_token(&mut layered.session, notes_window, first_press);
    let launched = request_launch(
        &mut layered,
        notes_instance,
        false,
        Some(&token),
        "/home/someone/picture.png",
    )
    .expect("Notes's own choice opens the file");
    assert_eq!(launched.as_deref(), Some(token.as_str()));

    refused(
        request_launch(
            &mut layered,
            notes_instance,
            true,
            Some(&token),
            "/home/someone/.config",
        ),
        "a handed token is no choice for a sandboxed caller",
    );

    let second_press = press(&mut layered, &mut notes);
    let confirmation = notes.activation_token(&mut layered.session, notes_window, second_press);
    request_launch(
        &mut layered,
        notes_instance,
        true,
        Some(&confirmation),
        "/home/someone/picture.png",
    )
    .expect("the chooser's confirmation opens the file");

    press(&mut layered, &mut notes);
    refused(
        request_launch(
            &mut layered,
            notes_instance,
            true,
            None,
            "/home/someone/picture.png",
        ),
        "input on the window of the launch a confined caller is named as",
    );

    // A launch the broker confined asks with a token handed to a launch,
    // though its request was not itself marked confined.
    let confined = layered.launch_from_the_menu("Notes");
    let _bus = layered.session.private_bus(&confined);
    layered.session.confine_launch(&confined);
    assert!(
        layered
            .session
            .runtime
            .wayland
            .forwarded_service_activation(&confirmation)
            .is_some(),
        "the handed token is still live, so only who asks decides"
    );
    refused(
        request_launch(
            &mut layered,
            DesktopApplicationInstance::Launch {
                serial: confined.serial,
            },
            false,
            Some(&confirmation),
            "/home/someone/picture.png",
        ),
        "a confined launch's request with a handed token",
    );
}

/// Opening a path through an app-writable symlink prompts the user with the resolved target and
/// launches only on Yes to that exact prompt.
/// Answering No, an unasked prompt ID, or an evicted prompt from queue overflow starts nothing.
#[test]
fn a_launch_through_a_link_starts_only_on_the_persons_yes() {
    seeddesk_test_seal::seal_test!();
    let mut layered = Layered::start();
    layered.list_v2(&[("mine", "co_dev", None)]);
    let viewer = from("mine", opening("my-viewer", "My Viewer", &["image/png"]));
    let answer = layered.update(USER_BUILD, std::slice::from_ref(&viewer), &[]);
    assert_eq!(
        listed_ids(&answer),
        [("my-viewer".to_owned(), true)],
        "{answer}"
    );
    let requested = Path::new("/home/someone/Downloads/picture.png");
    let target = Path::new("/home/someone/.bashrc");
    let questions = |layered: &Layered| -> Vec<u64> {
        layered
            .session
            .runtime
            .wayland
            .open_path_links
            .iter()
            .map(|question| question.id)
            .collect()
    };
    let press = |layered: &mut Layered, label: &str| {
        layered.session.advance(Duration::from_secs(1));
        let inventory = layered.session.inventory();
        let found = inventory.all(|node| node.role == "button" && node.label == label);
        assert_eq!(found.len(), 1, "the panel offers {label}");
        assert!(found[0].1.interaction.enabled, "{label} has settled");
        let point = centre(found[0].1);
        layered.session.click(point);
        layered.session.settle();
    };
    let answer = |layered: &mut Layered, question: u64, open: bool| {
        layered
            .session
            .runtime
            .handle_desktop_action_with_resources(
                DesktopAction::AnswerOpenPathLink { question, open },
                &mut PreparedPreferenceWrite::untagged(),
                &mut PreparedExecutableResponse::empty(),
            );
    };
    let before = layered.session.launches().len();

    layered
        .session
        .runtime
        .wait_on_open_path_link_for_harness("my-viewer", requested, target, true, None)
        .unwrap();
    layered.session.settle();
    assert_eq!(questions(&layered).len(), 1);
    assert_eq!(
        layered
            .session
            .runtime
            .wayland
            .desktop_appearance
            .scene_plane,
        ScenePlane::Exclusive,
        "the question stands on the desktop's protected route"
    );
    let declined = questions(&layered)[0];
    press(&mut layered, "Don't open");
    assert!(questions(&layered).is_empty());
    answer(&mut layered, declined, true);
    assert_eq!(
        layered.session.launches().len(),
        before,
        "a no opens nothing"
    );

    layered
        .session
        .runtime
        .wait_on_open_path_link_for_harness("my-viewer", requested, target, true, None)
        .unwrap();
    layered.session.settle();
    let accepted = questions(&layered)[0];
    answer(&mut layered, accepted + 1000, true);
    assert_eq!(
        layered.session.launches().len(),
        before,
        "nobody asked that"
    );
    press(&mut layered, "Open");
    assert!(questions(&layered).is_empty());
    let launched = layered.session.launches()[before..]
        .iter()
        .filter_map(HeadlessLaunch::started)
        .collect::<Vec<_>>();
    assert_eq!(launched.len(), 1, "the yes starts the launch");
    assert_eq!(launched[0].application_id, "my-viewer");
    answer(&mut layered, accepted, true);
    assert_eq!(
        layered.session.launches().len(),
        before + 1,
        "answered once"
    );

    // Nine questions while eight may wait: the first is given up.
    let first_asked = accepted + 1;
    for _ in 0..9 {
        layered
            .session
            .runtime
            .wait_on_open_path_link_for_harness("my-viewer", requested, target, true, None)
            .unwrap();
    }
    answer(&mut layered, first_asked, true);
    assert_eq!(
        layered.session.launches().len(),
        before + 1,
        "a question given up opens nothing"
    );
    answer(&mut layered, first_asked + 1, true);
    assert_eq!(layered.session.launches().len(), before + 2);
}

/// Opening a sandboxed repository app on a path that touches SeedDesk's own
/// places asks on the protected question card with standing, access and
/// sandbox identity. Don't allow opens nothing; Allow starts the launch and
/// brings its window forward; Always allow keeps the answer and a covered
/// launch carrying `kept_open_paths` starts without a question while a kept
/// read does not cover a writable target, a kept subfolder does not cover its
/// parent, a resumed link launch keeps its list, and a socket is refused.
#[test]
fn own_files_launch_questions_and_kept_answers_govern_sandboxed_open_path() {
    seeddesk_test_seal::seal_test!();
    use crate::desktop_protocol::{KeptOpenPath, OwnFilesAsk};
    use seeddesk_core::protected_places::{ProtectedPlaces, Standing};
    use std::os::unix::net::UnixListener;

    let mut layered = Layered::start();
    layered.list_v2(&[("mine", "co_dev", None)]);
    let viewer = from("mine", opening("my-viewer", "My Viewer", &["text/plain"]));
    let answer = layered.update(USER_BUILD, std::slice::from_ref(&viewer), &[]);
    assert_eq!(
        listed_ids(&answer),
        [("my-viewer".to_owned(), true)],
        "{answer}"
    );

    let root = tempfile::tempdir().unwrap();
    let root_path = std::fs::canonicalize(root.path()).unwrap();
    let home = root_path.join("home");
    let projects = root_path.join("projects");
    let checkout = projects.join("SeedDesk");
    let src = checkout.join("src");
    let sub = src.join("sub");
    std::fs::create_dir_all(checkout.join(".git/seeddesk")).unwrap();
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::create_dir_all(home.join(".config/seeddesk")).unwrap();
    let file_in_src = src.join("lib.rs");
    let file_in_sub = sub.join("mod.rs");
    let other_in_sub = sub.join("other.rs");
    seeddesk_atomic_file::write(&file_in_src, b"fn a() {}\n").unwrap();
    seeddesk_atomic_file::write(&file_in_sub, b"fn b() {}\n").unwrap();
    seeddesk_atomic_file::write(&other_in_sub, b"fn c() {}\n").unwrap();
    let link_to_sub = root_path.join("user-link.rs");
    std::os::unix::fs::symlink(&file_in_sub, &link_to_sub).unwrap();
    let sock_path = root_path.join("app.sock");
    let _socket = UnixListener::bind(&sock_path).unwrap();

    let (places, errors) = ProtectedPlaces::new(&home, &[], Some(&checkout));
    assert!(errors.is_empty(), "{errors:?}");
    layered.session.runtime.harness_open_path_places = Some(places);

    let spawn_open = |layered: &mut Layered, path: &Path, kept: Vec<KeptOpenPath>| -> Result<()> {
        layered.session.runtime.spawn_application_with_executable(
            "my-viewer".into(),
            LaunchPlacement {
                rectangle: Rect {
                    x: 0,
                    y: 0,
                    width: 640,
                    height: 480,
                },
                size: crate::desktop_protocol::LaunchSize::Desktop,
                desktop_initiated: true,
                person_input: true,
            },
            BTreeMap::from([(
                crate::desktop_protocol::REPOSITORY_APP_OPEN_PATH_PARAMETER.to_owned(),
                path.as_os_str().as_encoded_bytes().to_vec(),
            )]),
            LaunchActivationTarget::RegisteredApplication,
            LaunchActivationSource::Desktop,
            0,
            Default::default(),
            false,
            false,
            None,
            None,
            kept,
        )
    };
    let press = |layered: &mut Layered, label: &str| {
        layered.session.advance(Duration::from_secs(1));
        let inventory = layered.session.inventory();
        let found = inventory.all(|node| node.role == "button" && node.label == label);
        assert_eq!(found.len(), 1, "the panel offers {label}");
        assert!(found[0].1.interaction.enabled, "{label} has settled");
        let point = centre(found[0].1);
        layered.session.click(point);
        layered.session.settle();
    };
    let before = layered.session.launches().len();

    // 1. Socket target is refused with no card.
    assert!(spawn_open(&mut layered, &sock_path, Vec::new()).is_err());
    assert!(layered.session.runtime.wayland.open_path_links.is_empty());

    // 2. Own-files target publishes question with standing, write, and sandbox id.
    spawn_open(&mut layered, &file_in_src, Vec::new()).unwrap();
    layered.session.settle();
    assert_eq!(layered.session.runtime.wayland.open_path_links.len(), 1);
    let published = layered.session.runtime.wayland.open_path_links[0].clone();
    assert!(!published.link);
    let ask = published.own_files.as_ref().expect("own_files metadata");
    assert_eq!(ask.standing, Standing::Checkout);
    assert!(ask.write);
    assert!(!ask.sandbox_id.is_empty());
    assert_eq!(
        layered
            .session
            .runtime
            .wayland
            .desktop_appearance
            .scene_plane,
        ScenePlane::Exclusive
    );

    // Don't allow opens nothing.
    press(&mut layered, "Don't allow");
    assert!(layered.session.runtime.wayland.open_path_links.is_empty());
    assert_eq!(layered.session.launches().len(), before);

    // 3. Allow starts the launch and brings its window forward.
    spawn_open(&mut layered, &file_in_src, Vec::new()).unwrap();
    layered.session.settle();
    assert_eq!(layered.session.runtime.wayland.open_path_links.len(), 1);
    press(&mut layered, "Allow");
    assert!(layered.session.runtime.wayland.open_path_links.is_empty());
    let started: Vec<_> = layered.session.launches()[before..]
        .iter()
        .filter_map(HeadlessLaunch::started)
        .collect();
    assert_eq!(started.len(), 1);
    assert_eq!(started[0].application_id, "my-viewer");
    assert!(
        started[0].activation_token.is_some(),
        "Allow hands an activation token so the window comes forward"
    );

    // 4. Always allow keeps the answer in persistent state and starts the launch.
    let before_always = layered.session.launches().len();
    spawn_open(&mut layered, &src, Vec::new()).unwrap();
    layered.session.settle();
    press(&mut layered, "Always allow");
    assert!(layered.session.runtime.wayland.open_path_links.is_empty());
    assert_eq!(layered.session.launches().len(), before_always + 1);
    let persistent = layered
        .session
        .runtime
        .wayland
        .desktop_persistent_state
        .clone();
    let kept_entries = persistent["own_files_allowed"]
        .as_array()
        .expect("kept own_files_allowed saved");
    assert_eq!(kept_entries.len(), 1);
    assert_eq!(kept_entries[0]["write"], true);

    // 5. A launch carrying `kept_open_paths` covering the walked path starts
    // immediately without a question and with activation.
    let kept_sub_write = vec![KeptOpenPath {
        place: sub.as_os_str().as_encoded_bytes().to_vec(),
        write: true,
    }];
    let before_kept = layered.session.launches().len();
    spawn_open(&mut layered, &file_in_sub, kept_sub_write.clone()).unwrap();
    layered.session.settle();
    assert!(layered.session.runtime.wayland.open_path_links.is_empty());
    let kept_started: Vec<_> = layered.session.launches()[before_kept..]
        .iter()
        .filter_map(HeadlessLaunch::started)
        .collect();
    assert_eq!(kept_started.len(), 1);
    assert!(kept_started[0].activation_token.is_some());

    // 6. A kept read does not cover a writable target.
    let kept_sub_read = vec![KeptOpenPath {
        place: sub.as_os_str().as_encoded_bytes().to_vec(),
        write: false,
    }];
    spawn_open(&mut layered, &file_in_sub, kept_sub_read).unwrap();
    layered.session.settle();
    assert_eq!(layered.session.runtime.wayland.open_path_links.len(), 1);
    press(&mut layered, "Don't allow");

    // 7. A kept subfolder does not cover its parent folder.
    spawn_open(&mut layered, &src, kept_sub_write.clone()).unwrap();
    layered.session.settle();
    assert_eq!(layered.session.runtime.wayland.open_path_links.len(), 1);
    press(&mut layered, "Don't allow");

    // 8. A resumed launch after a link question preserves `kept_open_paths`:
    // symlink into kept `sub` asks ONLY the link question; retargeting the
    // link to another file inside `sub` before answering Open asks only the
    // link question again (still no own_files ask because `kept_open_paths`
    // survived the resume), and answering Open then launches cleanly.
    spawn_open(&mut layered, &link_to_sub, kept_sub_write).unwrap();
    layered.session.settle();
    assert_eq!(layered.session.runtime.wayland.open_path_links.len(), 1);
    assert!(layered.session.runtime.wayland.open_path_links[0].link);
    assert_eq!(
        layered.session.runtime.wayland.open_path_links[0].own_files, None,
        "covered kept path suppresses the own-files ask on the initial link walk"
    );
    std::fs::remove_file(&link_to_sub).unwrap();
    std::os::unix::fs::symlink(&other_in_sub, &link_to_sub).unwrap();
    press(&mut layered, "Open");
    assert_eq!(
        layered.session.runtime.wayland.open_path_links.len(),
        1,
        "changed link target asks again"
    );
    assert!(layered.session.runtime.wayland.open_path_links[0].link);
    assert_eq!(
        layered.session.runtime.wayland.open_path_links[0].own_files, None,
        "resumed launch kept its kept_open_paths list"
    );
    let before_resumed = layered.session.launches().len();
    press(&mut layered, "Open");
    assert!(layered.session.runtime.wayland.open_path_links.is_empty());
    assert_eq!(layered.session.launches().len(), before_resumed + 1);
    let _ = OwnFilesAsk {
        standing: Standing::Checkout,
        write: false,
        sandbox_id: String::new(),
    };
}

/// How many notifications the desktop holds with `summary`.
fn notifications_saying(session: &mut HeadlessSession, summary: &str) -> usize {
    // An ordinary desktop request first collects the notification host's
    // bounded asynchronous queue.
    let _ = session.ui_inventory();
    session.generation_state()["notifications"]["items"]
        .as_array()
        .expect("the notification list")
        .iter()
        .filter(|record| record["notification"]["summary"] == summary)
        .count()
}

/// Across SeedDesk build changes, an asset-repo app's background half waits for guardian
/// confirmation for the current build (verdicts for another build are refused).
/// A failed-rebuild notification is shown once and suppressed across same-build restarts.
#[test]
fn a_background_half_waits_for_its_build_to_be_confirmed_and_a_failed_rebuild_is_told_once() {
    seeddesk_test_seal::seal_test!();
    const SUMMARY: &str = "An app's background work did not start";
    let mut layered = Layered::start();
    layered.list(&["garden"]);
    layered.adopted("garden", None);
    let mut meter = from_garden(application("meter", "Meter"));
    meter.background = true;
    let (catalog, executables) =
        layered.write_applications("user", USER_BUILD, std::slice::from_ref(&meter));
    let answer = layered.exchange(serde_json::json!({
        "version": GENERATION_CONTROL_VERSION,
        "command": "update_user_applications",
        "catalog": catalog,
        "applications": executables,
        "build_inputs": {"meter": "a".repeat(64)},
        "removed": [],
    }));
    assert_eq!(
        listed_ids(&answer),
        [("meter".to_owned(), true)],
        "{answer}"
    );
    let identity = layered.exchange(serde_json::json!({
        "version": GENERATION_CONTROL_VERSION,
        "command": "broker_identity",
    }));
    let running = identity["build_id"]
        .as_str()
        .expect("the broker's build")
        .to_owned();

    layered.listed();
    assert!(layered.laid("meter"));
    assert!(layered
        .session
        .runtime
        .background_half_awaits_current_build("meter"));
    assert!(!layered
        .session
        .runtime
        .background_halves
        .contains_key("meter"));
    assert!(layered.session.runtime.background_half_deadline().is_none());

    let confirm = |seeddesk: &str| {
        serde_json::json!({
            "version": GENERATION_CONTROL_VERSION,
            "command": "confirm_user_applications",
            "seeddesk": seeddesk,
            "current": {},
            "failed": ["meter"],
        })
    };
    let refused = layered.exchange(confirm("an-earlier-build"));
    assert_eq!(refused["status"], "rejected", "{refused}");
    assert_eq!(notifications_saying(&mut layered.session, SUMMARY), 0);

    let answer = layered.exchange(confirm(&running));
    assert_eq!(
        listed_ids(&answer),
        [("meter".to_owned(), true)],
        "{answer}"
    );
    assert_eq!(notifications_saying(&mut layered.session, SUMMARY), 1);
    layered.exchange(confirm(&running));
    assert_eq!(
        notifications_saying(&mut layered.session, SUMMARY),
        1,
        "told once"
    );
    assert!(!layered
        .session
        .runtime
        .background_halves
        .contains_key("meter"));

    let mut layered = layered.restart();
    assert!(layered
        .session
        .runtime
        .background_half_awaits_current_build("meter"));
    let before = notifications_saying(&mut layered.session, SUMMARY);
    layered.exchange(confirm(&running));
    assert_eq!(
        notifications_saying(&mut layered.session, SUMMARY),
        before,
        "a restart of the same build does not tell the person again"
    );
    assert!(!layered
        .session
        .runtime
        .background_halves
        .contains_key("meter"));
}
