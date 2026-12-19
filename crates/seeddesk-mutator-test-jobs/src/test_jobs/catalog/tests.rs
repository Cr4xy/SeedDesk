use super::*;

/// Minimal tree covering hub files, non-hub/undeclared names, dependency chains, app-to-root group
/// joins, `@group` dependencies, unmapped files, unreadable `tjm.json`, and config files.
fn fixture() -> Catalog {
    let definitions = br#"{
        "hub_files": ["hub.py"],
        "groups": {"all": ["build-a", "build-b", "tests-x", "tests-y", "vm-z"], "payloads": ["build-b"]},
        "jobs": [
            {"id": "build-a", "kind": "build", "command": "true", "description": "Builds a.", "skip_hashing": true},
            {"id": "build-b", "kind": "build", "command": "true", "description": "Builds b.", "skip_hashing": true, "depends_on": ["build-a"]},
            {"id": "tests-x", "kind": "tests", "command": "true", "description": "Tests x.", "depends_on": ["build-b"]},
            {"id": "tests-y", "kind": "tests", "command": "true", "description": "Tests y."},
            {"id": "vm-z", "kind": "vm", "command": "true", "description": "Boots z.", "depends_on": ["@payloads"]}
        ]
    }"#;
    let app = br#"{
        "groups": {"all": ["build-app-demo", "tests-app-demo"], "payloads": ["build-app-demo"], "missing": ["tests-app-demo"]},
        "jobs": [
            {"id": "build-app-demo", "kind": "build", "command": "true", "description": "Builds demo.", "skip_hashing": true},
            {"id": "tests-app-demo", "kind": "tests", "command": "true", "description": "Tests demo.", "depends_on": ["build-app-demo"]},
            {"id": "tests-y", "kind": "tests", "command": "true", "description": "A second tests-y."}
        ]
    }"#;
    let files = [
        "TestJobDefinitions.json",
        "tjm.json",
        "hub.py",
        "notes.txt",
        "src/tjm.json",
        "src/a.rs",
        "src/b.rs",
        "docs/readme.md",
        "apps/demo/TestJobDefinitions.json",
        "apps/demo/tjm.json",
        "apps/demo/main.rs",
        "src/broken/tjm.json",
        "src/broken/c.rs",
    ]
    .map(str::to_owned);
    let mappings: BTreeMap<String, Result<Vec<u8>, String>> = [
        (
            "tjm.json",
            Ok(
                br#"{"hub.py": {"jobs": ["@all", "tests-y"]}, "notes.txt": {"jobs": ["@all"]}}"#
                    .to_vec(),
            ),
        ),
        (
            "src/tjm.json",
            Ok(br#"{"a.rs": {"jobs": ["tests-x", "unknown-job"], "flake": true}}"#.to_vec()),
        ),
        (
            "apps/demo/tjm.json",
            Ok(br#"{"main.rs": {"jobs": ["tests-app-demo"]}}"#.to_vec()),
        ),
        ("src/broken/tjm.json", Err("permission denied".to_owned())),
    ]
    .into_iter()
    .map(|(path, document)| (path.to_owned(), document))
    .collect();
    resolve(
        definitions,
        &[("apps/demo/TestJobDefinitions.json".to_owned(), app.to_vec())],
        &files,
        &mappings,
    )
    .unwrap()
}

fn ids(catalog: &Catalog, jobs: &[usize]) -> Vec<String> {
    jobs.iter()
        .map(|job| catalog.jobs[*job].id.clone())
        .collect()
}

fn file<'a>(catalog: &'a Catalog, path: &str) -> &'a CatalogFile {
    catalog
        .files
        .iter()
        .find(|file| file.path == path)
        .unwrap_or_else(|| panic!("{path} is listed"))
}

fn job<'a>(catalog: &'a Catalog, id: &str) -> &'a CatalogJob {
    catalog
        .jobs
        .iter()
        .find(|job| job.id == id)
        .unwrap_or_else(|| panic!("{id} is declared"))
}

#[test]
fn every_declared_job_is_read_and_an_apps_jobs_join_the_roots_groups() {
    let catalog = fixture();
    assert_eq!(
        catalog
            .jobs
            .iter()
            .map(|job| job.id.as_str())
            .collect::<Vec<_>>(),
        [
            "build-a",
            "build-b",
            "tests-x",
            "tests-y",
            "vm-z",
            "build-app-demo",
            "tests-app-demo"
        ],
        "SeedDesk's own jobs first, then each app's, and a repeated id only once"
    );
    assert_eq!(job(&catalog, "tests-y").description, "Tests y.");
    let demo = job(&catalog, "build-app-demo");
    assert_eq!(
        demo.declared_in.as_deref(),
        Some("apps/demo/TestJobDefinitions.json")
    );
    assert!(demo.skip_hashing);
    assert_eq!(
        demo.groups,
        ["all", "payloads"],
        "a group the root does not define joins nothing"
    );
    assert_eq!(job(&catalog, "build-a").declared_in, None);
    assert_eq!(
        ids(&catalog, &job(&catalog, "vm-z").needs),
        ["build-b", "build-app-demo"],
        "a group in depends_on stands for the merged group's members"
    );
    assert_eq!(
        ids(&catalog, &job(&catalog, "build-b").needed_by),
        ["tests-x", "vm-z"]
    );
    assert_eq!(
        ids(&catalog, &job(&catalog, "build-app-demo").needed_by),
        ["vm-z", "tests-app-demo"]
    );
}

#[test]
fn a_change_makes_pending_what_its_entry_names_and_everything_those_depend_on() {
    let catalog = fixture();
    let FileJobs::Mapped {
        named,
        needed,
        groups,
        ignored,
        hub,
        test,
    } = &file(&catalog, "src/a.rs").jobs
    else {
        panic!("src/a.rs has an entry");
    };
    assert_eq!(ids(&catalog, named), ["tests-x"]);
    assert_eq!(
        ids(&catalog, needed),
        ["build-a", "build-b"],
        "what a named job needs, transitively"
    );
    assert!(groups.is_empty());
    assert_eq!(ignored, &["unknown-job"], "a name no definition declares");
    assert!(!hub);
    assert!(test, "its entry marks a test file");
    assert_eq!(file(&catalog, "src/a.rs").count(), Some(3));

    let FileJobs::Mapped {
        named,
        needed,
        groups,
        ignored,
        hub,
        ..
    } = &file(&catalog, "hub.py").jobs
    else {
        panic!("hub.py has an entry");
    };
    assert!(hub);
    assert_eq!(groups, &["all"]);
    assert!(ignored.is_empty());
    assert_eq!(
        ids(&catalog, named),
        [
            "build-a",
            "build-b",
            "tests-x",
            "tests-y",
            "vm-z",
            "build-app-demo",
            "tests-app-demo"
        ],
        "a hub's group, with the members an app joined to it"
    );
    assert!(needed.is_empty(), "every job they need is named already");

    let FileJobs::Mapped { named, ignored, .. } = &file(&catalog, "notes.txt").jobs else {
        panic!("notes.txt has an entry");
    };
    assert!(named.is_empty());
    assert_eq!(
        ignored,
        &["@all"],
        "only a hub file's group makes anything pending"
    );
    assert_eq!(file(&catalog, "notes.txt").count(), Some(0));

    let FileJobs::Mapped { named, needed, .. } = &file(&catalog, "apps/demo/main.rs").jobs else {
        panic!("the app's file has an entry");
    };
    assert_eq!(ids(&catalog, named), ["tests-app-demo"]);
    assert_eq!(ids(&catalog, needed), ["build-app-demo"]);
}

#[test]
fn configuration_and_files_no_entry_describes_have_no_count_and_say_why() {
    let catalog = fixture();
    for path in [
        "TestJobDefinitions.json",
        "tjm.json",
        "src/tjm.json",
        "apps/demo/TestJobDefinitions.json",
        "apps/demo/tjm.json",
        "src/broken/tjm.json",
    ] {
        assert_eq!(file(&catalog, path).jobs, FileJobs::Configuration, "{path}");
        assert_eq!(file(&catalog, path).count(), None);
    }
    let reason = |path: &str| match &file(&catalog, path).jobs {
        FileJobs::Unmapped(reason) => reason.clone(),
        other => panic!("{path}: {other:?}"),
    };
    assert_eq!(reason("src/b.rs"), "src/tjm.json has no entry for it");
    assert_eq!(
        reason("docs/readme.md"),
        "its directory has no tjm.json, so no entry describes it"
    );
    assert_eq!(
        reason("src/broken/c.rs"),
        "src/broken/tjm.json could not be read: permission denied"
    );
}

#[test]
fn each_job_counts_the_files_that_name_it_and_the_files_that_start_it() {
    let catalog = fixture();
    let counts = |id: &str| {
        let job = job(&catalog, id);
        (job.named_by, job.started_by)
    };
    // Named by hub.py's own entry; started by it and, through tests-x, by
    // src/a.rs.
    assert_eq!(counts("tests-y"), (1, 1));
    assert_eq!(counts("tests-x"), (1, 2));
    assert_eq!(counts("build-a"), (0, 2));
    assert_eq!(counts("build-app-demo"), (0, 2));
    assert_eq!(counts("tests-app-demo"), (1, 2));
}

#[test]
fn the_ranking_puts_the_most_jobs_first_and_files_without_a_count_last() {
    let catalog = fixture();
    let ranked: Vec<&str> = catalog
        .ranked()
        .iter()
        .map(|index| catalog.files[*index].path.as_str())
        .collect();
    assert_eq!(
        ranked,
        [
            "hub.py",
            "src/a.rs",
            "apps/demo/main.rs",
            "notes.txt",
            "TestJobDefinitions.json",
            "apps/demo/TestJobDefinitions.json",
            "apps/demo/tjm.json",
            "docs/readme.md",
            "src/b.rs",
            "src/broken/c.rs",
            "src/broken/tjm.json",
            "src/tjm.json",
            "tjm.json",
        ]
    );
}

#[test]
fn a_definitions_file_that_cannot_be_parsed_is_reported() {
    let error = resolve(b"{not json", &[], &[], &BTreeMap::new()).unwrap_err();
    assert!(
        format!("{error:#}").contains("parse TestJobDefinitions.json"),
        "{error:#}"
    );
    let error = resolve(
        br#"{"jobs": []}"#,
        &[(
            "apps/demo/TestJobDefinitions.json".to_owned(),
            br#"{"jobs": "none"}"#.to_vec(),
        )],
        &[],
        &BTreeMap::new(),
    )
    .unwrap_err();
    assert!(
        format!("{error:#}").contains("parse apps/demo/TestJobDefinitions.json"),
        "{error:#}"
    );
}

#[test]
fn a_mapping_entry_without_a_list_of_jobs_leaves_its_file_unmapped_with_the_reason() {
    let catalog = resolve(
        br#"{"jobs": [{"id": "tests-x", "kind": "tests"}]}"#,
        &[],
        &["tjm.json".to_owned(), "a.rs".to_owned()],
        &[(
            "tjm.json".to_owned(),
            Ok(br#"{"a.rs": {"jobs": "tests-x"}}"#.to_vec()),
        )]
        .into_iter()
        .collect(),
    )
    .unwrap();
    assert_eq!(
        file(&catalog, "a.rs").jobs,
        FileJobs::Unmapped(
            "its entry in tjm.json cannot be read: it has no list of jobs".to_owned()
        )
    );
}

/// Git in a fixture of its own, away from any configuration of this machine.
fn git(directory: &Path, arguments: &[&str]) {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(directory)
        .args(arguments)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {arguments:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn tracked(directory: &Path, files: &[(&str, &str)]) {
    for (path, text) in files {
        let path = directory.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(path, text).unwrap();
    }
    git(directory, &["init", "-q"]);
    git(directory, &["add", "-A"]);
}

/// The catalog the overview reads composes a named asset repository's files
/// below its name, its apps' jobs after SeedDesk's own, and leaves out the
/// built-in app one of its apps takes the place of.
#[test]
fn a_named_repository_joins_the_catalog_below_its_name() {
    let seeddesk = tempfile::tempdir().unwrap();
    let declared = |id: &str| {
        format!(r#"{{"id": "{id}", "kind": "check", "command": "true", "description": "Checks."}}"#)
    };
    let app_definitions =
        |app: &str| format!(r#"{{"jobs": [{}]}}"#, declared(&format!("check-app-{app}")));
    let root_definitions = format!(
        r#"{{"jobs": [{}], "groups": {{}}, "hub_files": [], "app_job_slots": {{"check-app-": "app-catalog"}}}}"#,
        declared("app-catalog")
    );
    tracked(
        seeddesk.path(),
        &[
            ("TestJobDefinitions.json", &root_definitions),
            ("tjm.json", "{}"),
            ("apps/lamp/seeddesk-app.toml", ""),
            (
                "apps/lamp/TestJobDefinitions.json",
                &app_definitions("lamp"),
            ),
            ("apps/lamp/main.rs", ""),
            (
                "apps/lamp/tjm.json",
                r#"{"main.rs": {"jobs": ["check-app-lamp"]}, "seeddesk-app.toml": {"jobs": []}}"#,
            ),
            ("apps/notepad/seeddesk-app.toml", ""),
            (
                "apps/notepad/TestJobDefinitions.json",
                &app_definitions("notepad"),
            ),
            (
                "apps/notepad/tjm.json",
                r#"{"seeddesk-app.toml": {"jobs": ["check-app-notepad"]}}"#,
            ),
        ],
    );
    let repository = tempfile::tempdir().unwrap();
    tracked(
        repository.path(),
        &[
            (
                "tjm.json",
                r#"{"seeddesk-app-repository.toml": {"jobs": ["check-app-lamp"]}}"#,
            ),
            ("seeddesk-app-repository.toml", ""),
            ("lamp/seeddesk-app.toml", ""),
            ("lamp/TestJobDefinitions.json", &app_definitions("lamp")),
            ("lamp/src/main.rs", ""),
            (
                "lamp/tjm.json",
                r#"{"seeddesk-app.toml": {"jobs": ["check-app-lamp", "app-catalog"]}}"#,
            ),
            (
                "lamp/src/tjm.json",
                r#"{"main.rs": {"jobs": ["check-app-lamp"]}}"#,
            ),
        ],
    );
    let repositories = [AssetRepositoryCheckout {
        name: "our-apps".to_owned(),
        checkout: repository.path().to_owned(),
    }];
    let catalog = read_catalog_with(seeddesk.path(), &repositories).unwrap();
    assert_eq!(
        catalog
            .jobs
            .iter()
            .map(|job| job.id.as_str())
            .collect::<Vec<_>>(),
        ["app-catalog", "check-app-notepad", "check-app-lamp"],
        "SeedDesk's own apps first, then the repository's in place of the built-in lamp"
    );
    assert_eq!(
        job(&catalog, "check-app-lamp").declared_in.as_deref(),
        Some("app-repositories/our-apps/lamp/TestJobDefinitions.json")
    );
    assert!(catalog
        .files
        .iter()
        .all(|file| !file.path.starts_with("apps/lamp/")));
    let FileJobs::Mapped { named, .. } =
        &file(&catalog, "app-repositories/our-apps/lamp/src/main.rs").jobs
    else {
        panic!("a repository's file is mapped by its repository's own tjm.json");
    };
    assert_eq!(ids(&catalog, named), ["check-app-lamp"]);
    assert_eq!(
        file(&catalog, "app-repositories/our-apps/tjm.json").jobs,
        FileJobs::Configuration
    );
    let own = read_catalog(seeddesk.path()).unwrap();
    assert_eq!(
        own.jobs
            .iter()
            .map(|job| job.id.as_str())
            .collect::<Vec<_>>(),
        ["app-catalog", "check-app-lamp", "check-app-notepad"],
        "without a named repository the catalog is SeedDesk's own"
    );
}

#[test]
fn directory_hubs_grant_groups_to_descendants_but_not_sibling_prefixes() {
    let definitions = br#"{
        "hub_files": ["shared/", "exact.rs"],
        "groups": {"all": ["tests-x"]},
        "jobs": [{"id": "tests-x", "kind": "tests", "command": "true", "description": "Tests x."}]
    }"#;
    let paths = [
        "exact.rs",
        "shared/a.rs",
        "shared/nested/b.rs",
        "shared-other/c.rs",
    ];
    let mut files = vec![DEFINITIONS_FILE.to_owned()];
    let mut mappings = BTreeMap::new();
    for path in paths {
        let directory = directory_of(path);
        let mapping = mapping_path(directory);
        files.extend([path.to_owned(), mapping.clone()]);
        let leaf = path.rsplit('/').next().unwrap();
        mappings.insert(
            mapping,
            Ok(format!(r#"{{"{leaf}": {{"jobs": ["@all"]}}}}"#).into_bytes()),
        );
    }
    let catalog = resolve(definitions, &[], &files, &mappings).unwrap();
    for path in paths {
        let FileJobs::Mapped {
            hub,
            named,
            ignored,
            ..
        } = &file(&catalog, path).jobs
        else {
            panic!("mapped");
        };
        let expected = path != "shared-other/c.rs";
        assert_eq!(*hub, expected, "{path}");
        assert_eq!(
            ids(&catalog, named),
            if expected {
                vec!["tests-x".to_owned()]
            } else {
                Vec::new()
            }
        );
        assert_eq!(ignored.is_empty(), expected);
    }
}

#[test]
fn a_build_needed_only_for_its_outputs_starts_through_what_needs_them_and_its_check_starts_instead()
{
    let definitions = br#"{
        "hub_files": [],
        "groups": {},
        "jobs": [
            {"id": "build-runtime-core", "kind": "build", "command": "true", "description": "Builds core.", "skip_hashing": true, "built_when_needed": true},
            {"id": "check-production-core", "kind": "check", "command": "true", "description": "Checks core.", "checks_inputs_of": "build-runtime-core"},
            {"id": "vm-core", "kind": "vm", "command": "true", "description": "Boots core.", "depends_on": ["build-runtime-core"]}
        ]
    }"#;
    let files = ["TestJobDefinitions.json", "tjm.json", "core.rs", "guest.py"].map(str::to_owned);
    let mappings: BTreeMap<String, Result<Vec<u8>, String>> = [(
        "tjm.json".to_owned(),
        Ok(
            br#"{"core.rs": {"jobs": ["build-runtime-core"]}, "guest.py": {"jobs": ["vm-core"]}}"#
                .to_vec(),
        ),
    )]
    .into_iter()
    .collect();
    let catalog = resolve(definitions, &[], &files, &mappings).unwrap();

    let FileJobs::Mapped { named, needed, .. } = &file(&catalog, "core.rs").jobs else {
        panic!("core.rs has an entry");
    };
    assert_eq!(
        ids(&catalog, named),
        ["check-production-core"],
        "a change to the build's inputs runs their check, not the build"
    );
    assert!(needed.is_empty());

    let FileJobs::Mapped { named, needed, .. } = &file(&catalog, "guest.py").jobs else {
        panic!("guest.py has an entry");
    };
    assert_eq!(ids(&catalog, named), ["vm-core"]);
    assert_eq!(
        ids(&catalog, needed),
        ["build-runtime-core"],
        "a job that boots the build's outputs pulls it in"
    );
    assert_eq!(job(&catalog, "build-runtime-core").named_by, 1);
    assert_eq!(job(&catalog, "build-runtime-core").started_by, 1);
    assert_eq!(job(&catalog, "check-production-core").started_by, 1);
}
