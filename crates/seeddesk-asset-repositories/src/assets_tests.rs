use super::*;
use std::os::unix::fs::symlink;

fn package(root: &Path, id: &str, manifest: &str) {
    fs::create_dir_all(root.join(id)).unwrap();
    seeddesk_atomic_file::write(root.join(id).join(ASSET_MANIFEST), manifest).unwrap();
    seeddesk_atomic_file::write(root.join(id).join("theme.json"), "{}").unwrap();
}
const THEME: &str = "schema=1\nkind='theme'\nfile='theme.json'\n";

#[test]
fn mixed_discovery_keeps_valid_packages_and_independent_problems() {
    let root = tempfile::tempdir().unwrap();
    package(root.path(), "paper", THEME);
    package(
        root.path(),
        "bad",
        "schema=2\nkind='theme'\nfile='theme.json'",
    );
    package(root.path(), "both", THEME);
    seeddesk_atomic_file::write(root.path().join("both").join(APP_MANIFEST), "").unwrap();
    fs::create_dir(root.path().join("notes")).unwrap();
    fs::create_dir(root.path().join("sketchpad")).unwrap();
    seeddesk_atomic_file::write(root.path().join("sketchpad").join(APP_MANIFEST), "").unwrap();
    package(root.path(), ".hidden", THEME);
    let found = discover(root.path()).unwrap();
    assert_eq!(
        found
            .packages
            .iter()
            .map(|p| (&*p.id, p.kind))
            .collect::<Vec<_>>(),
        [
            ("paper", AssetKind::Theme),
            ("sketchpad", AssetKind::Application)
        ]
    );
    assert_eq!(
        found
            .problems
            .iter()
            .map(|p| p.directory.to_str().unwrap())
            .collect::<Vec<_>>(),
        ["bad", "both"]
    );
}

#[test]
fn permissions_belong_to_one_theme_and_never_default_to_all() {
    use crate::capabilities::ThemePermission::{
        DeformWindows, DrawOverlay, LinkControls, ReactToWindows, ReadPointer, ReadScreen,
        RunModule,
    };

    let root = tempfile::tempdir().unwrap();
    package(root.path(), "ordinary", THEME);
    package(root.path(), "empty", &format!("{THEME}permissions = []"));
    package(
        root.path(),
        "pointer",
        &format!("{THEME}permissions = ['read_pointer']"),
    );
    package(
        root.path(),
        "full",
        &format!(
            "{THEME}permissions = ['read_screen', 'draw_overlay', 'read_pointer', 'run_module', 'react_to_windows', 'deform_windows', 'link_controls']"
        ),
    );
    let found = discover(root.path()).unwrap();
    assert!(found.problems.is_empty(), "{:?}", found.problems);
    let requests = |name: &str| {
        &found
            .packages
            .iter()
            .find(|package| package.id == name)
            .unwrap()
            .theme_permissions
            .0
    };
    assert!(requests("ordinary").is_empty());
    assert!(requests("empty").is_empty());
    assert_eq!(requests("pointer"), &BTreeSet::from([ReadPointer]));
    assert_eq!(
        requests("full"),
        &BTreeSet::from([
            ReadScreen,
            DrawOverlay,
            ReadPointer,
            RunModule,
            ReactToWindows,
            DeformWindows,
            LinkControls
        ])
    );
    assert_eq!(found.packages.len(), 4);
    for refused in [
        "'read_screen'",
        "true",
        "[0]",
        "['read_screen', 'read_screen']",
        "['read_pointer', 'unknown']",
        "['*']",
        "['ReadScreen']",
        "[{ read_screen = {} }]",
        "{ read_pointer = true }",
    ] {
        let manifest = format!("{THEME}permissions = {refused}");
        assert!(
            parse_manifest("paper", manifest.as_bytes()).is_err(),
            "{refused}"
        );
    }
}

#[test]
fn strict_manifests_refuse_unknowns_traversal_and_unsupported_data() {
    for written in [
        "schema=1\nkind='font'\nfile='theme.json'",
        "schema=1\nkind='theme'\nfile='../theme.json'",
        "schema=1\nkind='theme'\nfile='/theme.json'",
        "schema=1\nkind='theme'\nfile='a//b'",
        "schema=1\nkind='theme'\nfile='a/./b'",
        "schema=1\nkind='theme'\nfile='theme.json'\nextra=true",
        "schema=1\nkind='theme'\nfile='theme.json'\nfile='b'",
        "schema=0\nkind='theme'\nfile='theme.json'",
    ] {
        assert!(
            parse_manifest("paper", written.as_bytes()).is_err(),
            "{written}"
        );
    }
    assert!(parse_manifest("paper", &vec![b' '; MAX_MANIFEST_BYTES + 1]).is_err());
    for id in ["", "Original", "3paper", "a/b", &"a".repeat(65)] {
        assert!(!valid_theme_id(id));
    }
    assert!(valid_theme_id("a--b-"));
}

#[test]
fn symlinks_missing_and_oversized_manifests_are_package_problems() {
    let root = tempfile::tempdir().unwrap();
    for id in ["file-link", "dir-link", "manifest-link", "missing", "large"] {
        package(root.path(), id, THEME);
    }
    fs::remove_file(root.path().join("file-link/theme.json")).unwrap();
    symlink(
        "../missing/theme.json",
        root.path().join("file-link/theme.json"),
    )
    .unwrap();
    seeddesk_atomic_file::write(
        root.path().join("dir-link").join(ASSET_MANIFEST),
        "schema=1\nkind='theme'\nfile='nested/theme.json'",
    )
    .unwrap();
    symlink("../missing", root.path().join("dir-link/nested")).unwrap();
    fs::remove_file(root.path().join("manifest-link").join(ASSET_MANIFEST)).unwrap();
    symlink(
        "../missing/seeddesk-asset.toml",
        root.path().join("manifest-link").join(ASSET_MANIFEST),
    )
    .unwrap();
    fs::remove_file(root.path().join("missing/theme.json")).unwrap();
    seeddesk_atomic_file::write(
        root.path().join("large").join(ASSET_MANIFEST),
        vec![b' '; MAX_MANIFEST_BYTES + 1],
    )
    .unwrap();
    let found = discover(root.path()).unwrap();
    assert!(found.packages.is_empty());
    assert_eq!(found.problems.len(), 5);
    let detailed = discover_source_detailed(&Files(root.path())).unwrap();
    assert_eq!(detailed.discovery, found);
    assert!(
        detailed.retryable.is_empty(),
        "definite source refusals settle"
    );
}

#[test]
fn detailed_discovery_preserves_legacy_results_and_retries_operational_errors() {
    use std::cell::Cell;
    struct Failing<'a> {
        files: Files<'a>,
        path: PathBuf,
        read: bool,
        failing: Cell<bool>,
    }
    // An existing custom Source need not implement either additive method.
    impl Source for Failing<'_> {
        fn directories(&self) -> Result<Vec<String>, String> {
            self.files.directories()
        }
        fn kind(&self, path: &Path) -> Result<Option<EntryKind>, String> {
            if !self.read && self.failing.get() && path == self.path {
                Err("temporary path inspection failure".into())
            } else {
                self.files.kind(path)
            }
        }
        fn read(&self, path: &Path, limit: usize) -> Result<Vec<u8>, String> {
            if self.read && self.failing.get() && path == self.path {
                Err("temporary manifest read failure".into())
            } else {
                self.files.read(path, limit)
            }
        }
    }
    let root = tempfile::tempdir().unwrap();
    package(
        root.path(),
        "paper",
        "schema=1\nkind='theme'\nfile='nested/theme.json'\n",
    );
    fs::create_dir(root.path().join("paper/nested")).unwrap();
    seeddesk_atomic_file::write(root.path().join("paper/nested/theme.json"), "{}").unwrap();
    package(root.path(), "good", THEME);
    package(root.path(), "bad", "malformed");
    for (path, read) in [
        ("paper/seeddesk-asset.toml", true),
        ("paper/nested", false),
        ("paper/nested/theme.json", false),
    ] {
        let source = Failing {
            files: Files(root.path()),
            path: path.into(),
            read,
            failing: Cell::new(true),
        };
        let failed = discover_source_detailed(&source).unwrap();
        assert_eq!(failed.retryable, BTreeSet::from([PathBuf::from("paper")]));
        assert_eq!(failed.discovery, discover_source(&source).unwrap());
        assert_eq!(
            failed
                .discovery
                .packages
                .iter()
                .map(|package| package.id.as_str())
                .collect::<Vec<_>>(),
            ["good"]
        );
        source.failing.set(false);
        let recovered = discover_source_detailed(&source).unwrap();
        assert!(recovered.retryable.is_empty());
        assert_eq!(
            recovered
                .discovery
                .packages
                .iter()
                .map(|package| package.id.as_str())
                .collect::<Vec<_>>(),
            ["good", "paper"]
        );
        assert_eq!(
            recovered.discovery.problems.len(),
            1,
            "permanent malformed neighbour remains isolated"
        );
    }
}

#[test]
fn a_broken_asset_manifest_is_named_by_place_not_by_its_lines() {
    let written = "schema = 1\nkind = \"theme\"\nfile = \"a.toml\"\n\"odd\\nkey\" = 1\n";
    let problem = parse_manifest("night", written.as_bytes()).unwrap_err();
    assert!(
        problem.starts_with("The asset manifest is invalid at line 4, column 1: "),
        "{problem}"
    );
    assert!(!problem.contains("TOML parse error"), "{problem}");
    assert!(!problem.contains("4 | "), "{problem}");
}
