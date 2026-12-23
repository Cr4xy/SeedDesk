use super::*;
use seeddesk_asset_repositories::RepositoryTrust;
use seeddesk_ui::appearance::theme::{bundle::AssetDecodeBudgets, Theme, ThemeName};

const MIB: u64 = 1024 * 1024;
const CO_DEV: WasmTrustContext = WasmTrustContext::CoDevRepository {
    approved_commit: true,
};
const EXTERNAL: WasmTrustContext = WasmTrustContext::ExternalRepository {
    approved_module: None,
    sighted: false,
};

const COMMIT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const THEME_MANIFEST: &str = "schema = 1\nkind = 'theme'\nfile = 'theme.json'\n";

fn approve(locations: &Locations, module: &[u8]) {
    configure(locations, RepositoryTrust::External);
    let name = seeddesk_asset_repositories::RepositoryName::parse("example").unwrap();
    let profile = seeddesk_asset_repositories::RepositoryRiskProfile {
        themes: vec!["candidate".to_owned()],
        theme_modules: BTreeMap::from([("candidate".to_owned(), bundle::sha256_hex(module))]),
        ..Default::default()
    };
    assert!(configuration::approve_commit_with_profile(
        locations,
        &name,
        COMMIT,
        &profile,
        &Default::default(),
        1
    )
    .unwrap());
}

fn unconfigured() -> (tempfile::TempDir, Locations) {
    let home = tempfile::tempdir().unwrap();
    let locations = Locations::under_home(home.path());
    (home, locations)
}

fn configure(locations: &Locations, trust: RepositoryTrust) {
    let listed = configuration::read(locations)
        .ok()
        .and_then(|configuration| {
            configuration
                .repositories
                .into_iter()
                .find(|entry| entry.name.as_str() == "example")
        });
    match listed {
        Some(entry) => {
            configuration::set_trust(locations, &entry.name, trust, None).unwrap();
        }
        None => {
            let entry = configuration::add_with_trust(
                locations,
                "https://example.invalid/example.git",
                None,
                trust,
            )
            .unwrap();
            assert_eq!(entry.name.as_str(), "example");
        }
    }
}

fn delta(owner: char, id: &str) -> ThemePreview {
    let mut theme = Theme::original();
    theme.name = id.to_owned();
    ThemePreview {
        schema: 1,
        owner: owner.to_string().repeat(32),
        themes: vec![RepositoryTheme {
            request: None,
            repository: "example".into(),
            id: id.into(),
            commit: COMMIT.to_owned(),
            theme,
        }],
        removed: vec![],
    }
}

#[track_caller]
fn begin_delta(
    home: &Path,
    owner: char,
    id: &str,
    candidate: &str,
    previous: &str,
) -> Result<Overlay> {
    Overlay::begin_with(home, &delta(owner, id), &[], candidate, previous)
}

#[track_caller]
fn commit_delta(home: &Path, owner: char, id: &str, candidate: &str, previous: &str) {
    begin_delta(home, owner, id, candidate, previous)
        .unwrap()
        .commit();
}

fn snapshot(revision: u64, theme: &str, high_contrast: bool) -> appearance::Snapshot {
    let mut current = appearance::Snapshot {
        revision,
        ..Default::default()
    };
    current.preferences.theme = ThemeName::new(theme).unwrap();
    current.preferences.high_contrast = high_contrast;
    current
}

#[track_caller]
fn assert_restores_theme(
    current: &appearance::Snapshot,
    expected_revision: u64,
    expected_theme: &str,
    run: impl FnOnce(&mut dyn FnMut(Operation) -> Result<Reply>) -> Result<()>,
) {
    let mut applied = false;
    let mut call = |operation: Operation| match operation {
        Operation::Query => Ok(Reply::Saved {
            snapshot: current.clone(),
        }),
        Operation::Apply {
            expected,
            preferences,
        } => {
            assert_eq!(expected, expected_revision);
            assert_eq!(preferences.theme.as_str(), expected_theme);
            assert!(
                preferences.high_contrast,
                "another preference edit must survive"
            );
            applied = true;
            Ok(Reply::Saved {
                snapshot: current.clone(),
            })
        }
        _ => panic!("unexpected appearance operation"),
    };
    run(&mut call).unwrap();
    assert!(applied);
}

fn example_work(root: &Path, changed_paths: Vec<String>) -> [AppWorktreeWork; 1] {
    [AppWorktreeWork {
        repository: "example".into(),
        commits: 1,
        uncommitted: false,
        head_oid: Some(COMMIT.to_owned()),
        base_oid: Some("b".repeat(40)),
        changed_paths,
        manual_integration_reasons: Vec::new(),
        path: root.into(),
        clone: root.into(),
        base_branch: "main".into(),
    }]
}

#[track_caller]
fn expect_collect_refused(
    spec: &seeddesk_ui::appearance::theme::ThemeBundleSpec,
    trust: WasmTrustContext,
    read: impl FnMut(&bundle::Declared) -> Result<Vec<u8>, SourceError>,
    context: &str,
) -> String {
    let Err(SourceError::Refused(refusal)) = bundle::collect(spec, trust, read) else {
        panic!("{context}");
    };
    refusal
}

fn test_wasm_module(bytes: &[u8]) -> seeddesk_ui::appearance::theme::BundleWasmModule {
    use seeddesk_ui::appearance::theme::{BundleWasmModule, WasmDecorationLayer, WasmOriginPolicy};
    BundleWasmModule {
        path: "module.wasm".into(),
        sha256: bundle::sha256_hex(bytes),
        max_fuel_per_frame: 500_000,
        max_memory_bytes: 65_536,
        origin: WasmOriginPolicy::HermeticSourceBuild {
            source_manifest: "module/Cargo.toml".into(),
            toolchain_pin: "1.95.0".into(),
            source_sha256: "0".repeat(64),
        },
        uses_pointer: false,
        deforms_windows: false,
        chrome_slots: Vec::new(),
        links_controls: false,
        allowed_layers: vec![WasmDecorationLayer::Background],
    }
}

struct TrustWatch<'a> {
    home: &'a Path,
    checked: Option<CheckedPreview>,
}

impl<'a> TrustWatch<'a> {
    fn new(home: &'a Path) -> Self {
        Self {
            home,
            checked: None,
        }
    }

    #[track_caller]
    fn check(&mut self) -> PreviewHeld {
        let validator = |co_developed: bool| format!("build+{co_developed}");
        let mut call = unchanged_selection;
        hold_preview_to_trust_with(self.home, &mut self.checked, &validator, &mut call).unwrap()
    }
}

#[test]
fn a_failed_app_activation_restores_the_exact_previous_theme_overlay() {
    let home = tempfile::tempdir().unwrap();
    commit_delta(home.path(), 'a', "prior", "prior-candidate", "original");
    let before = fs::read(repository::preview_path(home.path())).unwrap();
    let restore = fs::read(restore_path(home.path())).unwrap();
    let mixed = begin_delta(home.path(), 'b', "candidate", "mixed-candidate", "paper").unwrap();
    // The app transaction refused before its atomic registry switch.
    drop(mixed);
    assert_eq!(
        fs::read(repository::preview_path(home.path())).unwrap(),
        before
    );
    assert_eq!(fs::read(restore_path(home.path())).unwrap(), restore);
}

#[test]
fn ending_an_older_preview_never_erases_a_newer_overlay() {
    let home = tempfile::tempdir().unwrap();
    commit_delta(home.path(), 'a', "older", "older", "original");
    commit_delta(home.path(), 'b', "newer", "newer", "original");
    let before = fs::read(repository::preview_path(home.path())).unwrap();
    teardown_with(home.path(), "older", |_| {
        panic!("an older owner queries no preferences")
    })
    .unwrap();
    assert_eq!(
        fs::read(repository::preview_path(home.path())).unwrap(),
        before
    );
    teardown_with(home.path(), "newer", unchanged_selection).unwrap();
    assert!(!repository::preview_path(home.path()).exists());
}

#[test]
fn teardown_restores_only_a_preview_only_selection_using_the_current_revision() {
    let home = tempfile::tempdir().unwrap();
    commit_delta(home.path(), 'a', "candidate", "active", "paper");
    let current = snapshot(19, "repository:example:candidate", true);
    assert_restores_theme(&current, 19, "paper", |call| {
        teardown_with(home.path(), "active", call)
    });
}

#[test]
fn a_new_independent_theme_choice_survives_preview_teardown() {
    let home = tempfile::tempdir().unwrap();
    commit_delta(home.path(), 'a', "candidate", "active", "original");
    let current = snapshot(0, "paper", false);
    teardown_with(home.path(), "active", |operation| {
        assert!(matches!(operation, Operation::Query));
        Ok(Reply::Saved {
            snapshot: current.clone(),
        })
    })
    .unwrap();
}

#[test]
fn teardown_falls_back_to_original_when_the_previous_repository_theme_was_removed() {
    let home = tempfile::tempdir().unwrap();
    let installed = repository::catalogue_path(home.path());
    fs::create_dir_all(installed.parent().unwrap()).unwrap();
    seeddesk_atomic_file::write(
        &installed,
        RepositoryThemes {
            schema: 1,
            themes: delta('b', "removed").themes,
        }
        .to_bytes()
        .unwrap(),
    )
    .unwrap();
    commit_delta(
        home.path(),
        'a',
        "candidate",
        "active",
        "repository:example:removed",
    );
    let restore: Restore =
        serde_json::from_slice(&fs::read(restore_path(home.path())).unwrap()).unwrap();
    assert_eq!(restore.previous_selection, "repository:example:removed");
    fs::remove_file(installed).unwrap();
    let current = snapshot(21, "repository:example:candidate", true);
    assert_restores_theme(&current, 21, "original", |call| {
        teardown_with(home.path(), "active", call)
    });
}

#[test]
fn a_failed_mixed_activation_restores_a_preview_only_choice_with_a_revision_check() {
    let home = tempfile::tempdir().unwrap();
    let mut mixed = begin_delta(home.path(), 'a', "candidate", "mixed", "paper").unwrap();
    let current = snapshot(27, "repository:example:candidate", true);
    assert_restores_theme(&current, 27, "paper", |call| mixed.rollback_with(call));
    assert!(!repository::preview_path(home.path()).exists());
}

#[test]
fn theme_only_acceptance_retains_exact_sources_removals_and_a_restorable_data_proof() {
    use crate::gate::artifacts::{receipts, types::BuildReceipt};
    use crate::tests_prelude::test_repository;
    use std::os::unix::fs::PermissionsExt;

    let (_temporary, root) = test_repository();
    let workspace = ChatWorkspace::create(&root, 1910).unwrap();
    let source = tempfile::tempdir().unwrap();
    let package = source.path().join("candidate");
    fs::create_dir(&package).unwrap();
    seeddesk_atomic_file::write(package.join("seeddesk-asset.toml"), THEME_MANIFEST).unwrap();
    let theme = delta('a', "candidate").themes.remove(0).theme;
    seeddesk_atomic_file::write(
        package.join("theme.json"),
        serde_json::to_vec(&theme).unwrap(),
    )
    .unwrap();
    let work = example_work(
        source.path(),
        vec![
            "candidate/theme.json".into(),
            "removed/seeddesk-asset.toml".into(),
        ],
    );
    let references = references(&workspace, &work).unwrap();
    assert_eq!(
        references,
        ["repository:example:candidate", "repository:example:removed"]
    );
    let proof = ProtectedArtifactDirectory::create(workspace.build_proof_path.clone()).unwrap();
    let (_home, locations) = unconfigured();
    retain_in(&locations, &workspace, &proof, &references, &work).unwrap();
    let written = fs::read(proof.pinned_path().join(RETAINED)).unwrap();
    let retained = ThemePreview::read(&written).unwrap();
    assert_eq!(retained.owner, workspace.identity);
    assert_eq!(retained.themes[0].commit, COMMIT);
    assert_eq!(retained.themes[0].theme, theme);
    assert_eq!(retained.removed, ["repository:example:removed"]);
    assert_eq!(
        fs::metadata(proof.pinned_path().join(RETAINED))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o400
    );
    assert!(
        receipts::validate_protected_artifacts(&proof, true).is_err(),
        "data cannot stand for a runtime executable"
    );
    let scope = seeddesk_core::repository_apps::GateScope::assets([], references.clone()).unwrap();
    let receipt = BuildReceipt::gated(workspace.base_oid.clone(), scope);
    receipts::persist_protected_build(&proof, &receipt).unwrap();
    drop(proof);
    let (restored_receipt, restored) = receipts::restore_protected_build(&workspace)
        .unwrap()
        .unwrap();
    assert_eq!(restored_receipt, receipt);
    assert_eq!(
        fs::read(restored.pinned_path().join(RETAINED)).unwrap(),
        written
    );
    let deferred = BuildReceipt::gated(
        workspace.base_oid.clone(),
        seeddesk_core::repository_apps::GateScope::assets(
            ["example-app".into()],
            references.clone(),
        )
        .unwrap(),
    )
    .with_runtime_deferred();
    drop(restored);
    // A later acceptance starts with a fresh immutable proof directory.
    receipts::clear_protected_build(&workspace).unwrap();
    let proof = ProtectedArtifactDirectory::create(workspace.build_proof_path.clone()).unwrap();
    retain_in(&locations, &workspace, &proof, &references, &work).unwrap();
    receipts::persist_protected_build(&proof, &deferred).unwrap();
    drop(proof);
    let (restored_receipt, restored) = receipts::restore_protected_build(&workspace)
        .unwrap()
        .unwrap();
    assert_eq!(restored_receipt, deferred);
    assert_eq!(
        fs::read(restored.pinned_path().join(RETAINED)).unwrap(),
        written,
        "a mixed preview retains exact theme data while app payloads are deferred"
    );
    let mut unordered = references.clone();
    unordered.reverse();
    unordered.push(references[0].clone());
    // Neither an ignored delta with the same owner/scope nor later source
    // editing can replace the data accepted before a deferred app build.
    let ignored = workspace
        .path
        .join(seeddesk_core::repository_apps::THEME_PREVIEW_RELATIVE);
    assert!(
        !ignored.exists(),
        "acceptance needs no mutable worktree copy"
    );
    let mut replacement = retained.clone();
    replacement.themes[0].theme.label = "Later changed label".into();
    fs::create_dir_all(ignored.parent().unwrap()).unwrap();
    seeddesk_atomic_file::write(&ignored, replacement.to_bytes().unwrap()).unwrap();
    seeddesk_atomic_file::write(package.join("theme.json"), "later invalid source").unwrap();
    let completed = ProtectedArtifactDirectory::new().unwrap();
    copy_accepted(&workspace, &completed, &references).unwrap();
    assert_eq!(
        fs::read(completed.publication_path(RETAINED)).unwrap(),
        written
    );
    assert_eq!(
        accepted(&workspace, &completed, &references)
            .unwrap()
            .map(|accepted| accepted.delta),
        Some(retained.clone())
    );
    let missing = ProtectedArtifactDirectory::new().unwrap();
    assert!(
        accepted(&workspace, &missing, &references).is_err(),
        "missing protected data must never fall back to the ignored delta"
    );
    assert_eq!(
        accepted(&workspace, &restored, &unordered)
            .unwrap()
            .map(|accepted| accepted.delta),
        Some(retained)
    );
    assert!(
        accepted(&workspace, &restored, &[references[0].clone()]).is_err(),
        "the exact deletion set is mandatory"
    );
}

#[test]
fn theme_metadata_writes_replace_links_and_keep_home_directory_aliases() {
    use std::os::unix::fs::symlink;
    let directory = tempfile::tempdir().unwrap();
    let target = directory.path().join("person-content");
    seeddesk_atomic_file::write(&target, "preserve this").unwrap();
    let snapshot = directory.path().join("preview.json");
    symlink(&target, &snapshot).unwrap();
    assert!(read_optional(&snapshot).is_err());
    write_exact(&snapshot, b"replacement snapshot").unwrap();
    assert_eq!(fs::read(&snapshot).unwrap(), b"replacement snapshot");
    assert_eq!(fs::read(&target).unwrap(), b"preserve this");
    let linked = directory.path().join("linked-parent");
    symlink(directory.path(), &linked).unwrap();
    write_exact(&linked.join("preview.json"), b"through directory alias").unwrap();
    assert_eq!(fs::read(&snapshot).unwrap(), b"through directory alias");
    remove_exact(&linked.join("preview.json")).unwrap();
    assert!(!snapshot.exists());
    assert_eq!(fs::read(&target).unwrap(), b"preserve this");
    let fifo = directory.path().join("fifo");
    let name = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    assert!(read_optional(&fifo).is_err());
}

const PICTURE: &str = "<svg xmlns='http://www.w3.org/2000/svg'/>";
const SHADER: &str = "@fragment fn main() -> @location(0) vec4<f32> { return vec4<f32>(0.0); }";

fn bundled(id: &str, picture_path: &str) -> Theme {
    use seeddesk_ui::appearance::theme::{
        BundleAsset, BundleAssetKind, BundleMaterial, BundleMaterialRole, ThemeBundleSpec,
        BUNDLE_SCHEMA,
    };
    let mut theme = delta('a', id).themes.remove(0).theme;
    theme.bundle = Some(ThemeBundleSpec {
        bundle_schema: BUNDLE_SCHEMA,
        assets: vec![BundleAsset {
            id: "logo".into(),
            kind: BundleAssetKind::Svg,
            path: picture_path.into(),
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
    theme
}

struct BundleSource {
    _temporary: tempfile::TempDir,
    workspace: ChatWorkspace,
    source: tempfile::TempDir,
    /// The home whose asset repository list gives the trust retained
    /// previews are held to; it names no repository until a test lists one.
    _home: tempfile::TempDir,
    locations: Locations,
}

impl BundleSource {
    fn new(ids: &[&str]) -> Self {
        let (temporary, root) = crate::tests_prelude::test_repository();
        let workspace = ChatWorkspace::create(&root, 1911).unwrap();
        let source = tempfile::tempdir().unwrap();
        let (home, locations) = unconfigured();
        let this = Self {
            _temporary: temporary,
            workspace,
            source,
            _home: home,
            locations,
        };
        for id in ids {
            this.put(id, "seeddesk-asset.toml", THEME_MANIFEST);
            this.put(
                id,
                "theme.json",
                serde_json::to_string(&bundled(id, "pictures/logo.svg")).unwrap(),
            );
            this.put(id, "pictures/logo.svg", PICTURE);
            this.put(id, "materials/glow.wgsl", SHADER);
        }
        this
    }

    fn with_texture(id: &str, texture: &[u8]) -> Self {
        let source = Self::new(&[]);
        source.put(id, "seeddesk-asset.toml", THEME_MANIFEST);
        source.put(
            id,
            "theme.json",
            serde_json::to_string(&textured(id, texture)).unwrap(),
        );
        source.put(id, "assets/file", texture);
        source
    }

    fn put(&self, id: &str, path: &str, content: impl AsRef<[u8]>) {
        let path = self.source.path().join(id).join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(path, content).unwrap();
    }

    fn work(&self, ids: &[&str]) -> [AppWorktreeWork; 1] {
        example_work(
            self.source.path(),
            ids.iter().map(|id| format!("{id}/theme.json")).collect(),
        )
    }

    fn accept(&self, ids: &[&str]) -> Result<AcceptedThemes> {
        let work = self.work(ids);
        let references = references(&self.workspace, &work)?;
        let proof = ProtectedArtifactDirectory::new()?;
        retain_in(&self.locations, &self.workspace, &proof, &references, &work)?;
        crate::gate::artifacts::receipts::validate_protected_artifacts(&proof, false)?;
        Ok(accepted(&self.workspace, &proof, &references)?.expect("a theme delta"))
    }
}

fn preview_bundle(home: &Path, id: &str) -> PathBuf {
    repository::preview_bundle_dir(home, "example", id, COMMIT)
}

fn begin(home: &Path, accepted: &AcceptedThemes, candidate: &str) -> Result<Overlay> {
    Overlay::begin_with(
        home,
        &accepted.delta,
        &accepted.bundles,
        candidate,
        "original",
    )
}

fn unchanged_selection(_: Operation) -> Result<Reply> {
    Ok(Reply::Saved {
        snapshot: appearance::Snapshot::default(),
    })
}

#[test]
fn an_accepted_bundle_is_materialized_for_the_preview_before_it_is_published() {
    let source = BundleSource::new(&["candidate"]);
    let accepted = source.accept(&["candidate"]).unwrap();
    let home = tempfile::tempdir().unwrap();
    // Later worktree edits cannot reach the preview: the proof holds the bytes.
    source.put("candidate", "pictures/logo.svg", "later edit");
    begin(home.path(), &accepted, "active").unwrap().commit();
    let target = preview_bundle(home.path(), "candidate");
    assert_eq!(
        fs::read_to_string(target.join(repository::BUNDLE_MANIFEST_FILE)).unwrap(),
        serde_json::to_string(&bundled("candidate", "pictures/logo.svg")).unwrap()
    );
    assert_eq!(
        fs::read_to_string(target.join("pictures/logo.svg")).unwrap(),
        PICTURE
    );
    assert_eq!(
        fs::read_to_string(target.join("materials/glow.wgsl")).unwrap(),
        SHADER
    );
    let published =
        ThemePreview::read(&fs::read(repository::preview_path(home.path())).unwrap()).unwrap();
    assert_eq!(published, accepted.delta);
    // A deferred payload build copies the retained bundle with its delta.
    let copied = ProtectedArtifactDirectory::new().unwrap();
    for (name, file) in &accepted.bundles {
        copied
            .store_document(std::ffi::OsStr::new(name), &read_document(file).unwrap())
            .unwrap();
    }
    let reread = accepted.bundles.iter().map(|(name, _)| {
        (
            name.clone(),
            open_document(&copied.publication_path(name))
                .unwrap()
                .unwrap(),
        )
    });
    let again = tempfile::tempdir().unwrap();
    Overlay::begin_with(
        again.path(),
        &accepted.delta,
        &reread.collect::<Vec<_>>(),
        "copy",
        "original",
    )
    .unwrap()
    .commit();
    assert!(preview_bundle(again.path(), "candidate").is_dir());
    teardown_with(home.path(), "active", unchanged_selection).unwrap();
    assert!(!repository::preview_path(home.path()).exists());
    assert_eq!(
        fs::read_dir(repository::preview_bundles_root(home.path()))
            .unwrap()
            .count(),
        0,
        "ending the preview removes its bundle directories"
    );
}

#[test]
fn retain_refuses_bundle_files_that_differ_link_or_leave_the_package() {
    let source = BundleSource::new(&["mismatch", "linked", "folder", "escape"]);
    source.put("mismatch", "pictures/logo.svg", "<svg/>");
    let outside = tempfile::tempdir().unwrap();
    seeddesk_atomic_file::write(outside.path().join("logo.svg"), PICTURE).unwrap();
    let linked = source.source.path().join("linked/pictures/logo.svg");
    fs::remove_file(&linked).unwrap();
    std::os::unix::fs::symlink(outside.path().join("logo.svg"), &linked).unwrap();
    let folder = source.source.path().join("folder/pictures");
    fs::remove_dir_all(&folder).unwrap();
    std::os::unix::fs::symlink(outside.path(), &folder).unwrap();
    source.put(
        "escape",
        "theme.json",
        serde_json::to_string(&bundled("escape", "../outside.svg")).unwrap(),
    );
    for (id, expected) in [
        ("mismatch", "does not match the SHA-256"),
        ("linked", "cannot be previewed"),
        ("folder", "cannot be previewed"),
        ("escape", "must stay inside the bundle's folder"),
    ] {
        let error = source.accept(&[id]).unwrap_err();
        assert!(
            format!("{error:#}").contains(expected),
            "{id}: {error:#} should contain {expected}"
        );
    }
}

#[test]
fn rollback_restores_the_previous_previews_bundles_and_removes_only_its_own() {
    let source = BundleSource::new(&["older", "newer"]);
    let older = source.accept(&["older"]).unwrap();
    let newer = source.accept(&["newer"]).unwrap();
    let home = tempfile::tempdir().unwrap();
    begin(home.path(), &older, "older").unwrap().commit();
    let mut failed = begin(home.path(), &newer, "newer").unwrap();
    assert!(preview_bundle(home.path(), "older").is_dir());
    assert!(preview_bundle(home.path(), "newer").is_dir());
    failed.rollback_with(unchanged_selection).unwrap();
    assert!(preview_bundle(home.path(), "older").is_dir());
    assert!(!preview_bundle(home.path(), "newer").exists());
    // An activation dropped without rollback restores the same way.
    drop(begin(home.path(), &newer, "dropped").unwrap());
    assert!(preview_bundle(home.path(), "older").is_dir());
    assert!(!preview_bundle(home.path(), "newer").exists());
    // Keeping the newer preview retires the bundles only the older one named.
    begin(home.path(), &newer, "newer").unwrap().commit();
    assert!(!preview_bundle(home.path(), "older").exists());
    assert!(preview_bundle(home.path(), "newer").is_dir());
}

#[test]
fn a_retained_request_matches_only_the_exact_theme_source() {
    use seeddesk_asset_repositories::capabilities::{ThemePermission, ThemePermissions};
    let source = BundleSource::new(&["candidate", "plain"]);
    source.put(
        "candidate",
        "seeddesk-asset.toml",
        format!("{THEME_MANIFEST}permissions = ['draw_overlay', 'read_pointer', 'deform_windows']"),
    );
    source.put(
        "plain",
        "seeddesk-asset.toml",
        format!("{THEME_MANIFEST}permissions = []"),
    );
    let mut accepted = source.accept(&["candidate", "plain"]).unwrap();
    let bytes = fs::read(source.source.path().join("candidate/theme.json")).unwrap();
    assert!(bundle::requested_access(&ThemePermissions::default(), &bytes).is_none());
    let permissions = ThemePermissions(
        [
            ThemePermission::DrawOverlay,
            ThemePermission::ReadPointer,
            ThemePermission::DeformWindows,
        ]
        .into(),
    );
    let request = bundle::requested_access(&permissions, &bytes).unwrap();
    assert!(request.draw_overlay && request.read_pointer && request.deform_windows);
    assert!(!request.react_to_windows && !request.link_controls);
    assert!(!request.run_module && !request.read_screen);
    assert_eq!(request.source_sha256, bundle::sha256_hex(&bytes));
    assert_eq!(accepted.delta.themes[0].id, "candidate");
    assert_eq!(accepted.delta.themes[0].request.as_ref(), Some(&request));
    assert!(accepted.delta.themes[1].request.is_none());
    // Editing a worktree after acceptance cannot add a request to its proof.
    source.put(
        "candidate",
        "seeddesk-asset.toml",
        format!("{THEME_MANIFEST}permissions = ['read_screen']"),
    );
    let preview_home = tempfile::tempdir().unwrap();
    begin(preview_home.path(), &accepted, "active")
        .unwrap()
        .commit();
    let published =
        ThemePreview::read(&fs::read(repository::preview_path(preview_home.path())).unwrap())
            .unwrap();
    assert_eq!(published, accepted.delta);
    assert!(!Locations::under_home(preview_home.path())
        .theme_permissions()
        .exists());
    // Adding whitespace leaves the parsed theme unchanged.
    let mut changed = bytes;
    changed.push(b' ');
    accepted.delta.themes[0].request = bundle::requested_access(&permissions, &changed);
    let home = tempfile::tempdir().unwrap();
    let error = begin(home.path(), &accepted, "damaged").err().unwrap();
    assert!(format!("{error:#}").contains("different theme file"));
    assert!(!repository::preview_path(home.path()).exists());
    assert!(!preview_bundle(home.path(), "candidate").exists());
}

#[test]
fn a_damaged_retained_bundle_publishes_no_preview() {
    let source = BundleSource::new(&["candidate"]);
    let accepted = source.accept(&["candidate"]).unwrap();
    let (name, file) = &accepted.bundles[0];
    let mut document: RetainedBundle =
        serde_json::from_slice(&read_document(file).unwrap()).unwrap();
    let damaged = document.files.get_mut("pictures/logo.svg").unwrap();
    damaged.replace_range(0..2, "00");
    let copy = tempfile::tempdir().unwrap();
    let path = copy.path().join(name);
    seeddesk_atomic_file::write(&path, serde_json::to_vec(&document).unwrap()).unwrap();
    let home = tempfile::tempdir().unwrap();
    let error = Overlay::begin_with(
        home.path(),
        &accepted.delta,
        &[(name.clone(), open_document(&path).unwrap().unwrap())],
        "damaged",
        "original",
    )
    .err()
    .unwrap();
    assert!(format!("{error:#}").contains("does not match the SHA-256"));
    assert!(!repository::preview_path(home.path()).exists());
    assert!(!preview_bundle(home.path(), "candidate").exists());
    let missing = Overlay::begin_with(home.path(), &accepted.delta, &[], "missing", "original")
        .err()
        .unwrap();
    assert!(format!("{missing:#}").contains("run make check again"));
}

fn one_asset_bundle(
    kind: seeddesk_ui::appearance::theme::BundleAssetKind,
    max_bytes: u64,
    bytes: &[u8],
) -> seeddesk_ui::appearance::theme::ThemeBundleSpec {
    use seeddesk_ui::appearance::theme::{BundleAsset, ThemeBundleSpec, BUNDLE_SCHEMA};
    ThemeBundleSpec {
        bundle_schema: BUNDLE_SCHEMA,
        assets: vec![BundleAsset {
            id: "file".into(),
            kind,
            path: "assets/file".into(),
            sha256: bundle::sha256_hex(bytes),
            max_bytes,
        }],
        materials: Vec::new(),
        wasm: None,
        accent: None,
        background_image: None,
        fonts: seeddesk_ui::appearance::theme::BundleFonts::default(),
    }
}

#[test]
fn bundle_size_limits_are_the_budgets_the_renderer_applies_for_the_themes_trust() {
    use seeddesk_ui::appearance::theme::{bundle::budgets_for_trust, BundleAssetKind};
    // The whole-bundle limit sizes the retained preview document for any
    // trust, so no trust may allow more than the default budgets.
    assert_eq!(
        bundle::MAX_TOTAL_BYTES,
        bundle::total_limit(&AssetDecodeBudgets::DEFAULT)
    );
    assert!(bundle::total_limit(&AssetDecodeBudgets::STRICT_UNTRUSTED) <= bundle::MAX_TOTAL_BYTES);
    for kind in [
        BundleAssetKind::Font,
        BundleAssetKind::Svg,
        BundleAssetKind::Texture,
        BundleAssetKind::NormalMap,
        BundleAssetKind::RoughnessMap,
        BundleAssetKind::Mesh3d,
        BundleAssetKind::Audio,
    ] {
        let largest = kind.max_allowed_bytes();
        // Every limit a valid theme may declare is kept exactly for a
        // co-developed theme, up to the kind's own largest; an external
        // theme is held to its strict budget as well.
        for max_bytes in [1, largest / 2, largest] {
            let spec = one_asset_bundle(kind, max_bytes, b"");
            spec.validate().expect("the declaration is valid");
            for trust in [CO_DEV, EXTERNAL] {
                let expected = max_bytes.min(budgets_for_trust(trust).max_file_bytes(kind));
                let declared = bundle::declared(&spec, trust).expect("declared");
                assert_eq!(declared[0].limit, expected, "{kind:?} {trust:?}");
                assert_eq!(
                    declared[0].limited_by.is_some(),
                    expected < max_bytes,
                    "{kind:?} {trust:?}"
                );
            }
            assert_eq!(
                bundle::declared(&spec, CO_DEV).unwrap()[0].limit,
                max_bytes,
                "{kind:?}"
            );
        }
        // A declaration beyond the kind's largest never widens it.
        let spec = one_asset_bundle(kind, largest + 1, b"");
        assert!(spec.validate().is_err(), "{kind:?}");
        assert_eq!(
            bundle::asset_limit(&spec.assets[0], &AssetDecodeBudgets::DEFAULT),
            largest,
            "{kind:?}"
        );
    }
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

#[test]
fn a_texture_larger_than_eight_mebibytes_within_its_declaration_is_collected() {
    use seeddesk_ui::appearance::theme::BundleAssetKind;
    let texture = png(16, 16, 9 * 1024 * 1024);
    let spec = one_asset_bundle(BundleAssetKind::Texture, texture.len() as u64, &texture);
    spec.validate()
        .expect("a 9 MiB texture is a valid declaration");
    let files = bundle::collect(&spec, CO_DEV, |declared| {
        assert_eq!(declared.limit, texture.len() as u64);
        Ok(texture.clone())
    })
    .expect("the texture is within its declared limit");
    bundle::verify(&spec, CO_DEV, &files).expect("the collected files verify");
    assert_eq!(files["assets/file"].len(), texture.len());

    let short = one_asset_bundle(BundleAssetKind::Texture, texture.len() as u64 - 1, &texture);
    assert!(matches!(
        bundle::collect(&short, CO_DEV, |_| Ok(texture.clone())),
        Err(SourceError::Refused(_))
    ));

    // A theme from an external repository is held to the renderer's strict
    // 8 MiB, and told so, whether its files are read or retained ones are
    // verified again.
    let refusal = expect_collect_refused(
        &spec,
        EXTERNAL,
        |_| Ok(texture.clone()),
        "an external theme's 9 MiB texture is refused",
    );
    const REFUSAL: &str = "The theme bundle file \"assets/file\" holds 9 MiB, more than the \
        8 MiB a texture in a theme from an external repository may hold.";
    assert_eq!(refusal, REFUSAL);
    assert_eq!(
        bundle::verify(&spec, EXTERNAL, &files).unwrap_err(),
        REFUSAL
    );
}

#[test]
fn an_external_theme_is_held_to_the_strict_asset_count_and_total() {
    use seeddesk_ui::appearance::theme::{BundleAsset, BundleAssetKind};
    let strict = AssetDecodeBudgets::STRICT_UNTRUSTED;
    // More assets than the strict count, each tiny: valid, and fine for a
    // co-developed theme.
    let mut crowded = one_asset_bundle(BundleAssetKind::Svg, 64, PICTURE.as_bytes());
    crowded.assets = (0..=strict.max_bundle_asset_count)
        .map(|index| BundleAsset {
            id: format!("file-{index}"),
            path: format!("assets/file-{index}"),
            ..crowded.assets[0].clone()
        })
        .collect();
    crowded.validate().expect("the declaration is valid");
    bundle::collect(&crowded, CO_DEV, |_| Ok(PICTURE.into())).expect("a co-developed theme");
    let refusal = expect_collect_refused(
        &crowded,
        EXTERNAL,
        |_| panic!("nothing is read for a bundle listing too many files"),
        "an external theme listing too many files is refused",
    );
    assert_eq!(
        refusal,
        format!(
            "The theme bundle lists {} files; a theme from an external repository may list at most {}.",
            strict.max_bundle_asset_count + 1,
            strict.max_bundle_asset_count
        )
    );

    // Nine textures of 8 MiB each fit every per-file budget but hold 72 MiB,
    // beyond the strict 64 MiB total.
    let texture = png(16, 16, 8 * MIB as usize);
    let mut heavy = one_asset_bundle(BundleAssetKind::Texture, 8 * MIB, &texture);
    heavy.assets = (0..9)
        .map(|index| BundleAsset {
            id: format!("texture-{index}"),
            path: format!("textures/{index}"),
            ..heavy.assets[0].clone()
        })
        .collect();
    heavy.validate().expect("the declaration is valid");
    bundle::collect(&heavy, CO_DEV, |_| Ok(texture.clone())).expect("a co-developed theme");
    let refusal = expect_collect_refused(
        &heavy,
        EXTERNAL,
        |_| Ok(texture.clone()),
        "an external theme over the strict total is refused",
    );
    assert_eq!(
        refusal,
        "The pictures, fonts, meshes, sounds and text documents of the theme bundle together hold \
         more than 64 MiB, the most a theme from an external repository may hold."
    );
}

fn textured(id: &str, bytes: &[u8]) -> Theme {
    let mut theme = delta('a', id).themes.remove(0).theme;
    theme.bundle = Some(one_asset_bundle(
        seeddesk_ui::appearance::theme::BundleAssetKind::Texture,
        bytes.len() as u64,
        bytes,
    ));
    theme
}

fn previewed_only_from_a_co_developed_repository(texture: &[u8], refusal: &str) {
    let source = BundleSource::with_texture("large", texture);

    // The broker draws a preview from a repository its list does not name,
    // or names as external, as an external theme: the gate refuses it.
    for trust in [None, Some(RepositoryTrust::External)] {
        if let Some(trust) = trust {
            configure(&source.locations, trust);
        }
        let error = source.accept(&["large"]).unwrap_err();
        let error = format!("{error:#}");
        assert!(
            error.contains("The theme bundle file \"assets/file\"") && error.ends_with(refusal),
            "{trust:?}: {error}"
        );
    }

    // From a co-developed repository it keeps the default budgets.
    configure(&source.locations, RepositoryTrust::CoDev);
    let accepted = source.accept(&["large"]).unwrap();

    // Publication holds it again to the trust the list gives when it runs.
    let (home, locations) = unconfigured();
    configure(&locations, RepositoryTrust::External);
    let error = format!(
        "{:#}",
        begin(home.path(), &accepted, "external").err().unwrap()
    );
    assert!(error.ends_with(refusal), "{error}");
    assert!(!repository::preview_path(home.path()).exists());
    assert!(!preview_bundle(home.path(), "large").exists());
    configure(&locations, RepositoryTrust::CoDev);
    begin(home.path(), &accepted, "co-developed")
        .unwrap()
        .commit();
    assert_eq!(
        fs::read(preview_bundle(home.path(), "large").join("assets/file")).unwrap(),
        texture
    );
}

#[test]
fn a_texture_past_the_strict_limit_is_previewed_only_from_a_co_developed_repository() {
    previewed_only_from_a_co_developed_repository(
        &png(16, 16, 9 * MIB as usize),
        "The theme bundle file \"assets/file\" holds 9 MiB, more than the 8 MiB a texture in a \
         theme from an external repository may hold.",
    );
}

#[test]
fn a_texture_past_the_strict_dimension_is_previewed_only_from_a_co_developed_repository() {
    // A few bytes on disk, 4096×4096 pixels by its header: within every
    // file size, beyond the 2048 pixels a side the renderer allows a theme
    // from an external repository.
    let texture = png(4096, 4096, 64);
    previewed_only_from_a_co_developed_repository(
        &texture,
        "The theme bundle file \"assets/file\" was refused: the image is 4096x4096, beyond \
         the 2048 pixel dimension limit. A theme from an external repository is held to \
         tighter limits than SeedDesk's own themes.",
    );
}

#[test]
fn a_preview_is_drawn_with_the_trust_the_repository_list_gives() {
    let (_home, locations) = unconfigured();
    let offered = |repository: &str| preview_offered(&locations, repository, COMMIT);
    let external = |program| Offered {
        trust: EXTERNAL,
        program,
    };
    // A list naming no such repository, and no list at all, draw it as
    // external, as the broker does.
    assert_eq!(
        offered("example"),
        external(ProgramRefusal::PreviewUnlisted)
    );
    configure(&locations, RepositoryTrust::CoDev);
    assert_eq!(offered("example").trust, CO_DEV);
    assert_eq!(offered("other"), external(ProgramRefusal::PreviewUnlisted));
    configure(&locations, RepositoryTrust::External);
    assert_eq!(offered("example"), external(ProgramRefusal::Preview));
    // Not even at exactly the approved commit is a preview approved.
    approve(&locations, MODULE);
    assert_eq!(offered("example"), external(ProgramRefusal::Preview));
    // A list that cannot be read withholds nothing and trusts nothing.
    seeddesk_atomic_file::write(locations.configuration(), "not a list").unwrap();
    assert_eq!(
        offered("example"),
        external(ProgramRefusal::PreviewUnreadable)
    );
}

const MODULE: &[u8] = b"\0asm\x01\0\0\0";

fn source_with_program() -> BundleSource {
    let source = BundleSource::new(&["candidate"]);
    let mut theme = bundled("candidate", "pictures/logo.svg");
    theme.bundle.as_mut().unwrap().wasm = Some(test_wasm_module(MODULE));
    source.put(
        "candidate",
        "theme.json",
        serde_json::to_string(&theme).unwrap(),
    );
    source.put("candidate", "module.wasm", MODULE);
    source
}

/// A preview of exactly the approved commit, with exactly the approved
/// program, is still refused it, at the gate and when Try publishes: its
/// files come from a worktree that only carries the commit's name.
#[test]
fn a_preview_never_runs_an_external_program_even_at_the_approved_commit() {
    let source = source_with_program();
    source.put(
        "candidate",
        "seeddesk-asset.toml",
        format!("{THEME_MANIFEST}permissions = ['run_module']"),
    );
    let refusal = "The theme brings a small program, and a preview never runs a program from an \
                   external repository.";
    let refused = |error: anyhow::Error, expected: &str| {
        let error = format!("{error:#}");
        assert!(error.ends_with(expected), "{error}");
    };
    refused(
        source.accept(&["candidate"]).unwrap_err(),
        "A preview runs a program only from a repository listed there as your development \
         repository.",
    );
    approve(&source.locations, MODULE);
    refused(source.accept(&["candidate"]).unwrap_err(), refusal);

    // Accepted while the repository was co-developed, it is refused when it
    // is published once the repository is external, approved or not.
    configure(&source.locations, RepositoryTrust::CoDev);
    let accepted = source.accept(&["candidate"]).unwrap();
    let (home, locations) = unconfigured();
    approve(&locations, MODULE);
    refused(
        begin(home.path(), &accepted, "active").err().unwrap(),
        refusal,
    );
    assert!(!preview_bundle(home.path(), "candidate").exists());

    // A co-developed preview runs its program, and one shown is withdrawn
    // when its repository becomes external, although its commit is approved.
    configure(&locations, RepositoryTrust::CoDev);
    begin(home.path(), &accepted, "active").unwrap().commit();
    let mut watch = TrustWatch::new(home.path());
    assert_eq!(watch.check(), PreviewHeld::Shown);
    approve(&locations, MODULE);
    let PreviewHeld::Withdrawn(withdrawn) = watch.check() else {
        panic!("the preview is withdrawn");
    };
    assert!(withdrawn.program);
    assert_eq!(withdrawn.reason, refusal);
    assert!(!repository::preview_path(home.path()).exists());
    assert!(!preview_bundle(home.path(), "candidate").exists());
}

#[test]
fn a_module_is_refused_where_the_renderer_would_never_load_it() {
    use seeddesk_ui::appearance::theme::BundleAssetKind;
    let module = MODULE.to_vec();
    let mut spec = one_asset_bundle(BundleAssetKind::Svg, 64, PICTURE.as_bytes());
    spec.wasm = Some(test_wasm_module(&module));
    spec.validate().expect("the declaration is valid");
    let read = |declared: &bundle::Declared| {
        Ok(if declared.path == "module.wasm" {
            module.clone()
        } else {
            PICTURE.into()
        })
    };
    let files = bundle::collect(&spec, CO_DEV, read).expect("a co-developed theme's module");
    bundle::verify(&spec, CO_DEV, &files).unwrap();
    let refusal = expect_collect_refused(
        &spec,
        EXTERNAL,
        read,
        "an external theme's module is refused",
    );
    let approved = WasmTrustContext::for_repository_theme(
        false,
        appearance::theme::ModuleDigest::parse(&bundle::sha256_hex(&module)),
        false,
    );
    bundle::collect(&spec, approved, read).expect("an approved external theme's module");
    bundle::verify(&spec, approved, &files).unwrap();
    let other = WasmTrustContext::for_repository_theme(
        false,
        Some(appearance::theme::ModuleDigest::new([7; 32])),
        false,
    );
    assert!(bundle::verify(&spec, other, &files).is_err());
    let expected = "The theme brings a small program. A program from an external repository runs \
                    only after you approve a commit holding exactly that program in Settings, \
                    under Asset Repositories.";
    assert_eq!(refusal, expected);
    assert_eq!(
        bundle::verify(&spec, EXTERNAL, &files).unwrap_err(),
        expected
    );
}

#[test]
fn a_shown_preview_is_withdrawn_when_its_repository_becomes_external() {
    let texture = png(16, 16, 9 * MIB as usize);
    let source = BundleSource::with_texture("large", &texture);
    configure(&source.locations, RepositoryTrust::CoDev);
    let accepted = source.accept(&["large"]).unwrap();
    let (home, locations) = unconfigured();
    configure(&locations, RepositoryTrust::CoDev);
    begin(home.path(), &accepted, "active").unwrap().commit();

    // A validator per trust, as the installer's: build and trust.
    let mut watch = TrustWatch::new(home.path());

    assert_eq!(watch.check(), PreviewHeld::Shown);
    assert!(repository::preview_path(home.path()).exists());
    assert!(watch.checked.is_some());

    // Checked again under the same validators, nothing is read: a damaged
    // file it would refuse goes unnoticed.
    let file = preview_bundle(home.path(), "large").join("assets/file");
    seeddesk_atomic_file::write(&file, png(16, 16, 64)).unwrap();
    let recorded = watch.checked.clone();
    assert_eq!(watch.check(), PreviewHeld::Shown);
    assert_eq!(watch.checked, recorded);
    assert!(repository::preview_path(home.path()).exists());
    seeddesk_atomic_file::write(&file, &texture).unwrap();

    // Made external, the broker would draw it under the strict budgets the
    // renderer refuses it by: the preview is withdrawn as when Try ends.
    configure(&locations, RepositoryTrust::External);
    let PreviewHeld::Withdrawn(withdrawn) = watch.check() else {
        panic!("the preview is withdrawn");
    };
    assert_eq!(
        (withdrawn.repository.as_str(), withdrawn.id.as_str()),
        ("example", "large")
    );
    assert_eq!(
        withdrawn.reason,
        "The theme bundle file \"assets/file\" holds 9 MiB, more than the 8 MiB a texture in \
         a theme from an external repository may hold."
    );
    assert_eq!(watch.checked, None);
    assert!(!repository::preview_path(home.path()).exists());
    assert!(!preview_bundle(home.path(), "large").exists());
    // Ending Try afterwards finds nothing left to restore.
    teardown_with(home.path(), "active", unchanged_selection).unwrap();
}

#[test]
fn a_damaged_bundle_file_is_refused_in_plain_words() {
    use seeddesk_ui::appearance::theme::BundleAssetKind;
    // A texture that starts like a PNG but has no IHDR chunk.
    let mut damaged = png(16, 16, 64);
    damaged[12..16].copy_from_slice(b"XXXX");
    let spec = one_asset_bundle(BundleAssetKind::Texture, 64, &damaged);
    for trust in [CO_DEV, EXTERNAL] {
        let refusal = expect_collect_refused(
            &spec,
            trust,
            |_| Ok(damaged.clone()),
            "a damaged texture is refused",
        );
        assert_eq!(
            refusal,
            "The texture file \"assets/file\" in the theme bundle is damaged or not in a \
             supported format."
        );
    }
}

#[test]
fn a_picture_with_scripting_is_refused_for_what_it_holds() {
    use seeddesk_ui::appearance::theme::BundleAssetKind;
    let picture = b"<svg xmlns='http://www.w3.org/2000/svg'><script>alert(1)</script></svg>";
    let linked =
        b"<svg xmlns='http://www.w3.org/2000/svg'><image href='https://example.invalid/a.png'/></svg>";
    for bytes in [&picture[..], &linked[..]] {
        let spec = one_asset_bundle(BundleAssetKind::Svg, bytes.len() as u64, bytes);
        let refusal = expect_collect_refused(
            &spec,
            CO_DEV,
            |_| Ok(bytes.to_vec()),
            "a picture with scripting or links is refused",
        );
        assert_eq!(
            refusal,
            "The SVG picture file \"assets/file\" in the theme bundle contains scripting or a \
             reference to other content, which themes may not use."
        );
    }
}

#[test]
fn text_bundle_assets_validate_utf8_nul_and_trust_budgets() {
    use seeddesk_ui::appearance::theme::{AssetDecodeBudgets, BundleAsset, BundleAssetKind};
    let story = b"The night ferry crosses the harbour.\n";
    let spec = one_asset_bundle(BundleAssetKind::Text, story.len() as u64, story);
    for trust in [CO_DEV, EXTERNAL] {
        let collected = bundle::collect(&spec, trust, |_| Ok(story.to_vec()))
            .expect("valid UTF-8 text document is accepted");
        assert_eq!(collected["assets/file"], story);
    }

    for bad in [&b"hello\0world"[..], &[0x68, 0x69, 0xFF, 0xFE][..]] {
        let spec = one_asset_bundle(BundleAssetKind::Text, bad.len() as u64, bad);
        for trust in [CO_DEV, EXTERNAL] {
            let refusal = expect_collect_refused(
                &spec,
                trust,
                |_| Ok(bad.to_vec()),
                "invalid UTF-8 or NUL text document is refused",
            );
            assert_eq!(
                refusal,
                "The text document file \"assets/file\" in the theme bundle is damaged or not in \
                 a supported format."
            );
        }
    }

    // Over STRICT_UNTRUSTED (512 KiB) but within DEFAULT (1 MiB): accepted for CoDev, refused for External.
    let large = vec![b'a'; (AssetDecodeBudgets::STRICT_UNTRUSTED.max_text_bytes + 1) as usize];
    let spec = one_asset_bundle(BundleAssetKind::Text, large.len() as u64, &large);
    assert!(bundle::collect(&spec, CO_DEV, |_| Ok(large.clone())).is_ok());
    let refusal = expect_collect_refused(
        &spec,
        EXTERNAL,
        |_| Ok(large.clone()),
        "external text asset over strict budget is refused",
    );
    assert!(
        refusal.contains("text document") && refusal.contains("512 KiB"),
        "{refusal}"
    );

    // Cumulative text bytes are capped per bundle (2 MiB strict / 4 MiB default).
    let chunk = vec![b'a'; AssetDecodeBudgets::STRICT_UNTRUSTED.max_text_bytes as usize];
    let mut multi = one_asset_bundle(BundleAssetKind::Text, chunk.len() as u64, &chunk);
    multi.assets = (0..5)
        .map(|idx| BundleAsset {
            id: format!("text-{idx}"),
            path: format!("text/page-{idx}.txt"),
            ..multi.assets[0].clone()
        })
        .collect();
    multi.validate().expect("2.5 MiB fits default 4 MiB cap");
    assert!(bundle::collect(&multi, CO_DEV, |_| Ok(chunk.clone())).is_ok());
    let refusal = expect_collect_refused(
        &multi,
        EXTERNAL,
        |_| Ok(chunk.clone()),
        "external text total over 2 MiB is refused",
    );
    assert!(refusal.contains("2 MiB"), "{refusal}");
}

#[test]
fn background_image_requires_decodable_non_interlaced_png() {
    use seeddesk_ui::appearance::theme::{BundleAssetKind, BundleBackgroundImage};

    const VALID_1X1_PNG: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f,
        0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x10,
        0x54, 0x32, 0xfe, 0x0f, 0x00, 0x02, 0x14, 0x01, 0x66, 0x04, 0xe0, 0xde, 0x7f, 0x00, 0x00,
        0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];
    let with_bg = |bytes: &[u8]| {
        let mut spec = one_asset_bundle(BundleAssetKind::Texture, bytes.len() as u64, bytes);
        let id = spec.assets[0].id.clone();
        spec.background_image = Some(BundleBackgroundImage {
            asset: id,
            rotate_portrait: false,
        });
        spec
    };

    // Valid decodable non-interlaced PNG passes for both trust levels.
    let valid_spec = with_bg(VALID_1X1_PNG);
    for trust in [CO_DEV, EXTERNAL] {
        bundle::collect(&valid_spec, trust, |_| Ok(VALID_1X1_PNG.to_vec()))
            .expect("valid non-interlaced PNG background image is accepted");
    }

    // JPEG background image is refused as unsupported background image format.
    let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xC0, 0, 11, 8];
    jpeg.extend(16_u16.to_be_bytes());
    jpeg.extend(16_u16.to_be_bytes());
    jpeg.extend([1, 1, 0x11, 0]);
    let jpeg_spec = with_bg(&jpeg);
    let refusal = expect_collect_refused(
        &jpeg_spec,
        CO_DEV,
        |_| Ok(jpeg.clone()),
        "JPEG background image is refused",
    );
    assert!(refusal.contains("non-interlaced PNG"), "{refusal}");

    // Interlaced PNG background image is refused.
    let mut interlaced = png(16, 16, 64);
    interlaced[28] = 1;
    let interlaced_spec = with_bg(&interlaced);
    let refusal = expect_collect_refused(
        &interlaced_spec,
        CO_DEV,
        |_| Ok(interlaced.clone()),
        "interlaced PNG background image is refused",
    );
    assert!(refusal.contains("non-interlaced PNG"), "{refusal}");

    // Header-only / corrupt PNG (no valid IDAT/IEND) is refused as damaged.
    let corrupt = png(16, 16, 64);
    let corrupt_spec = with_bg(&corrupt);
    let refusal = expect_collect_refused(
        &corrupt_spec,
        CO_DEV,
        |_| Ok(corrupt.clone()),
        "corrupt PNG background image is refused",
    );
    assert!(refusal.contains("damaged"), "{refusal}");
}

#[test]
fn ending_a_preview_removes_it_even_when_the_selection_cannot_be_restored() {
    let home = tempfile::tempdir().unwrap();
    commit_delta(home.path(), 'a', "candidate", "active", "original");
    let error = teardown_with(home.path(), "active", |_| {
        Err(anyhow::anyhow!("the desktop is not answering"))
    })
    .unwrap_err();
    assert!(
        format!("{error:#}").contains("the earlier theme could not be chosen again"),
        "{error:#}"
    );
    // Nothing retries Try's end, so nothing of the preview stays published.
    assert!(!repository::preview_path(home.path()).exists());
    assert!(!restore_path(home.path()).exists());
}

#[test]
fn ending_a_preview_follows_the_desktops_pending_answers() {
    let home = tempfile::tempdir().unwrap();
    commit_delta(home.path(), 'a', "candidate", "active", "paper");
    let current = snapshot(19, "repository:example:candidate", false);
    // As the desktop answers: Query and Apply are Pending until the Poll for
    // their job.
    let mut asked = Vec::new();
    let mut applied = None;
    teardown_with(home.path(), "active", |operation| {
        asked.push(serde_json::to_value(&operation).unwrap()["kind"].clone());
        Ok(match operation {
            Operation::Query => Reply::Pending { job: 1 },
            Operation::Apply { preferences, .. } => {
                applied = Some(preferences.theme.as_str().to_owned());
                Reply::Pending { job: 2 }
            }
            Operation::Poll { .. } => Reply::Saved {
                snapshot: current.clone(),
            },
            Operation::Import { .. } => unreachable!(),
        })
    })
    .unwrap();
    assert_eq!(asked, ["query", "poll", "apply", "poll"]);
    assert_eq!(applied.as_deref(), Some("paper"));
    assert!(!repository::preview_path(home.path()).exists());
}

#[test]
fn an_unreadable_preview_bundle_alone_is_looked_at_again() {
    let source = BundleSource::new(&["first", "second"]);
    configure(&source.locations, RepositoryTrust::CoDev);
    let accepted = source.accept(&["first", "second"]).unwrap();
    let (home, locations) = unconfigured();
    configure(&locations, RepositoryTrust::CoDev);
    begin(home.path(), &accepted, "active").unwrap().commit();
    let mut watch = TrustWatch::new(home.path());
    let missing = preview_bundle(home.path(), "second").join("materials/glow.wgsl");
    fs::remove_file(&missing).unwrap();
    assert_eq!(watch.check(), PreviewHeld::Shown);
    let recorded = watch.checked.clone().unwrap().bundles;
    assert_eq!(
        recorded.keys().collect::<Vec<_>>(),
        ["repository:example:first"]
    );
    // The next pass reads "first" no more: a damaged file it would refuse
    // goes unnoticed. "second" is looked at again, and recorded once whole.
    seeddesk_atomic_file::write(
        preview_bundle(home.path(), "first").join("pictures/logo.svg"),
        PICTURE.replace("svg'", "svg' "),
    )
    .unwrap();
    seeddesk_atomic_file::write(&missing, SHADER).unwrap();
    assert_eq!(watch.check(), PreviewHeld::Shown);
    assert_eq!(
        watch.checked.unwrap().bundles.keys().collect::<Vec<_>>(),
        ["repository:example:first", "repository:example:second"]
    );
}

/// Try reads the replaced selection under the installation lock because the desktop keeps one
/// waiting Query per caller, so concurrent callers would clobber each other.
#[test]
fn a_preview_reads_the_selection_it_replaces_under_the_installation_lock() {
    let home = tempfile::tempdir().unwrap();
    let lock_path =
        seeddesk_asset_repositories::lock::installation_lock(&Locations::under_home(home.path()));
    let mut asked = 0;
    Overlay::begin_asking(
        home.path(),
        &delta('a', "candidate"),
        &[],
        "active",
        |operation| {
            assert!(matches!(operation, Operation::Query));
            asked += 1;
            assert!(
                lock::acquire(&lock_path, LockPurpose::Installation, Wait::No)
                    .unwrap()
                    .is_none(),
                "the Query runs while the installation lock is held"
            );
            Ok(Reply::Saved {
                snapshot: snapshot(0, "paper", false),
            })
        },
    )
    .unwrap()
    .commit();
    assert_eq!(asked, 1);
    let restore: Restore =
        serde_json::from_slice(&fs::read(restore_path(home.path())).unwrap()).unwrap();
    assert_eq!(restore.previous_selection, "paper");
}

/// Restoring the earlier theme succeeds only once the desktop confirms it saved; a refusal or
/// Pending timeout fails and is reported unless an external change meanwhile chose an offered
/// theme.
#[test]
fn a_restore_the_desktop_did_not_save_is_reported_as_failed() {
    seeddesk_test_seal::seal_test!();
    let clock_directory = tempfile::tempdir().unwrap();
    let clock = seeddesk_core::clock::harness::HarnessClock::install(clock_directory.path());
    clock.opt_in_watchdog(APPEARANCE_SERVICE);
    let previewed = || snapshot(31, "repository:example:candidate", false);
    let paper = snapshot(31, "paper", false);
    for (case, apply, requery) in [
        (
            "refused",
            Reply::Unavailable {
                reason: "Another appearance change is being saved.".into(),
            },
            previewed(),
        ),
        ("unfinished", Reply::Pending { job: 3 }, previewed()),
        (
            "overtaken",
            Reply::Unavailable {
                reason: "The choices changed meanwhile.".into(),
            },
            paper.clone(),
        ),
    ] {
        let home = tempfile::tempdir().unwrap();
        commit_delta(home.path(), 'a', "candidate", "active", "paper");
        let mut queries = 0;
        let result = teardown_with(home.path(), "active", |operation| match operation {
            Operation::Query => {
                queries += 1;
                Ok(Reply::Saved {
                    snapshot: if queries == 1 {
                        previewed()
                    } else {
                        requery.clone()
                    },
                })
            }
            Operation::Apply { .. } => Ok(apply.clone()),
            Operation::Poll { job } => {
                clock.advance(APPEARANCE_SERVICE_BOUND);
                Ok(Reply::Pending { job })
            }
            Operation::Import { .. } => panic!("{case}: unexpected import"),
        });
        assert!(
            !repository::preview_path(home.path()).exists(),
            "{case}: the preview is removed either way"
        );
        match case {
            "overtaken" => result.unwrap_or_else(|error| panic!("{case}: {error:#}")),
            _ => {
                let error = format!("{:#}", result.expect_err(case));
                assert!(
                    error.contains("the earlier theme could not be chosen again"),
                    "{case}: {error}"
                );
                let reason = match &apply {
                    Reply::Unavailable { reason } => reason.as_str(),
                    _ => "the desktop did not finish choosing the earlier theme again",
                };
                assert!(error.contains(reason), "{case}: {error}");
            }
        }
    }

    for (asked, reason, said) in [
        (
            "query",
            appearance::service::RELOADED,
            "the desktop was reloaded before it answered",
        ),
        (
            "query",
            appearance::service::REPLACED,
            "the desktop no longer has the answer to which theme is chosen",
        ),
        (
            "apply",
            appearance::service::REPLACED,
            "the desktop could not confirm whether the change was saved",
        ),
    ] {
        let home = tempfile::tempdir().unwrap();
        commit_delta(home.path(), 'a', "candidate", "active", "paper");
        let unavailable = || Reply::Unavailable {
            reason: reason.into(),
        };
        let error = teardown_with(home.path(), "active", |operation| match operation {
            Operation::Query => {
                if asked == "query" {
                    return Ok(unavailable());
                }
                Ok(Reply::Saved {
                    snapshot: previewed(),
                })
            }
            Operation::Apply { .. } => Ok(unavailable()),
            _ => panic!("{asked}: unexpected operation"),
        })
        .expect_err(asked);
        let error = format!("{error:#}");
        assert!(error.contains(said), "{asked}: {error}");
        assert!(!error.contains(reason), "{asked}: {error}");
    }

    // A failed activation's withdrawal reports the same.
    let home = tempfile::tempdir().unwrap();
    let mut mixed = begin_delta(home.path(), 'a', "candidate", "mixed", "paper").unwrap();
    let error = mixed
        .rollback_with(|operation| match operation {
            Operation::Query => Ok(Reply::Saved {
                snapshot: previewed(),
            }),
            Operation::Apply { .. } => Ok(Reply::Unavailable {
                reason: "Another appearance change is being saved.".into(),
            }),
            _ => panic!("unexpected operation"),
        })
        .expect_err("a refused restore is reported");
    assert!(
        format!("{error:#}").contains("Another appearance change is being saved."),
        "{error:#}"
    );
}

#[test]
fn preview_and_install_validate_bundle_fonts_and_sample_audio_wav_bounds() {
    use seeddesk_ui::appearance::theme::{
        sounds::{Sound, Sounds},
        BundleAssetKind, BundleFonts, Face,
    };

    let make_pcm16_wav = |rate: u32, samples: &[i16]| {
        let data_bytes = (samples.len() * 2) as u32;
        let mut out = Vec::with_capacity(44 + data_bytes as usize);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data_bytes).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16_u32.to_le_bytes());
        out.extend_from_slice(&1_u16.to_le_bytes());
        out.extend_from_slice(&1_u16.to_le_bytes());
        out.extend_from_slice(&rate.to_le_bytes());
        out.extend_from_slice(&(rate * 2).to_le_bytes());
        out.extend_from_slice(&2_u16.to_le_bytes());
        out.extend_from_slice(&16_u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_bytes.to_le_bytes());
        for &s in samples {
            out.extend_from_slice(&s.to_le_bytes());
        }
        out
    };

    // 1. Valid TTF font passes collect/verify; WOFF2 and truncated/corrupt fonts are refused.
    let valid_ttf = Face::Orbitron.proportional_bytes().unwrap();
    let mut font_spec = one_asset_bundle(BundleAssetKind::Font, valid_ttf.len() as u64, valid_ttf);
    font_spec.fonts = BundleFonts {
        interface: Some("file".into()),
        heading: None,
        display: None,
        monospace: None,
    };
    let collected = bundle::collect(&font_spec, CO_DEV, |_| Ok(valid_ttf.to_vec()))
        .expect("valid TTF font passes preview collect");
    bundle::verify(&font_spec, EXTERNAL, &collected).expect("valid TTF passes external verify");

    let woff2 = b"wOF2\x00\x01\x00\x00\x00\x00\x00\x20";
    let woff_spec = one_asset_bundle(BundleAssetKind::Font, 1024, woff2);
    let err = bundle::collect(&woff_spec, CO_DEV, |_| Ok(woff2.to_vec())).unwrap_err();
    assert!(
        err.to_string().contains("TrueType or OpenType"),
        "unexpected refusal: {err}"
    );

    let corrupt_ttf = b"\x00\x01\x00\x00not-real-sfnt-tables";
    let corrupt_spec = one_asset_bundle(BundleAssetKind::Font, 1024, corrupt_ttf);
    assert!(bundle::collect(&corrupt_spec, CO_DEV, |_| Ok(corrupt_ttf.to_vec())).is_err());

    // 2. Sound::Sample WAV validation: valid <=3s WAV passes; >3s WAV, NaN float WAV, and non-WAV
    //    (Ogg) are refused when referenced by Sound::Sample.
    let mut sounds = Sounds::original();
    sounds.notification = Sound::Sample {
        asset: "file".into(),
        gain: 0.25,
        variation: None,
        stereo: false,
    };

    let valid_wav = make_pcm16_wav(48_000, &vec![400_i16; 4_800]);
    let wav_spec = one_asset_bundle(BundleAssetKind::Audio, valid_wav.len() as u64, &valid_wav);
    let audio_files =
        bundle::collect_for_sounds(&wav_spec, Some(&sounds), CO_DEV, |_| Ok(valid_wav.clone()))
            .expect("valid sample WAV passes collect");
    bundle::verify_for_sounds(&wav_spec, Some(&sounds), EXTERNAL, &audio_files)
        .expect("valid sample WAV passes external verify");

    let too_long_wav = make_pcm16_wav(8_000, &vec![100_i16; 8_000 * 3 + 16]);
    let long_spec = one_asset_bundle(
        BundleAssetKind::Audio,
        too_long_wav.len() as u64,
        &too_long_wav,
    );
    let err = bundle::collect_for_sounds(&long_spec, Some(&sounds), CO_DEV, |_| {
        Ok(too_long_wav.clone())
    })
    .unwrap_err();
    assert!(
        err.to_string().contains("longer than"),
        "expected over-duration refusal, got: {err}"
    );

    // Non-WAV FLAC header (passes generic validate_audio_header) is refused for Sound::Sample.
    let mut flac = Vec::with_capacity(42);
    flac.extend_from_slice(b"fLaC");
    flac.push(0x80); // last metadata block, type 0 = STREAMINFO
    flac.extend_from_slice(&[0x00, 0x00, 0x22]); // 34 bytes
    flac.extend_from_slice(&[0u8; 10]); // block/frame sizes
                                        // sample_rate = 48_000 (20 bits), channels-1 = 0 (3 bits), bps-1 = 15 (5 bits), total_samples = 4800 (36 bits)
    let packed: u64 = (48_000_u64 << 44) | (15_u64 << 36) | 4_800_u64;
    flac.extend_from_slice(&packed.to_be_bytes());
    flac.extend_from_slice(&[0u8; 16]); // MD5
    let flac_spec = one_asset_bundle(BundleAssetKind::Audio, 1024, &flac);
    let err = bundle::collect_for_sounds(&flac_spec, Some(&sounds), CO_DEV, |_| Ok(flac.clone()))
        .unwrap_err();
    assert!(
        err.to_string().contains("WAV"),
        "expected WAV format refusal, got: {err}"
    );
}
