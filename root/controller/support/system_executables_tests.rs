use super::*;
use std::{collections::BTreeMap, os::unix::fs::symlink};

/// A fixed name the merged-sbin alias resolves, and a helper's ordered known
/// locations: the shapes the controller's own lookups take.
const RUNUSER_PATH: &str = "/usr/sbin/runuser";
const DOCUMENT_PORTAL: &[&str] = &[
    "/usr/libexec/xdg-document-portal",
    "/usr/lib/xdg-document-portal",
];

/// Real directory trees and links, with explicit ownership metadata so tests
/// need neither root nor the host's distribution or namespace UID mapping.
struct Tree {
    root: tempfile::TempDir,
    owners: BTreeMap<PathBuf, u32>,
}

impl Tree {
    fn new() -> Self {
        let tree = Self {
            root: tempfile::tempdir().unwrap(),
            owners: BTreeMap::new(),
        };
        tree.directory("/", 0o755);
        tree
    }

    fn path(&self, path: &Path) -> PathBuf {
        self.root.path().join(path.strip_prefix("/").unwrap())
    }

    fn directory(&self, path: &str, mode: u32) {
        let path = self.path(Path::new(path));
        fs::create_dir_all(&path).unwrap();
        for parent in path
            .ancestors()
            .take_while(|parent| parent.starts_with(self.root.path()))
        {
            fs::set_permissions(parent, fs::Permissions::from_mode(0o755)).unwrap();
        }
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    fn executable(&self, path: &str) {
        let path = Path::new(path);
        self.directory(path.parent().unwrap().to_str().unwrap(), 0o755);
        let path = self.path(path);
        seeddesk_root_atomic_file::write(&path, b"fixture executable").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn link(&self, path: &str, target: &str) {
        let path = Path::new(path);
        self.directory(path.parent().unwrap().to_str().unwrap(), 0o755);
        symlink(target, self.path(path)).unwrap();
    }

    fn resolve(&self, path: &str) -> Result<PathBuf> {
        resolved_system_executable_with(self, Path::new(path), "fixture executable")?
            .context("fixture executable is absent")
    }

    fn helper(&self, candidates: &[&str]) -> Result<PathBuf> {
        first_verified_path(candidates, |path| {
            resolved_system_executable_with(self, path, "fixture helper")
        })
    }

    fn mode(&self, path: &str, mode: u32) {
        fs::set_permissions(self.path(Path::new(path)), fs::Permissions::from_mode(mode)).unwrap();
    }
}

impl SystemFilesystem for Tree {
    fn metadata(&self, path: &Path) -> io::Result<StablePathMetadata> {
        let mut metadata =
            StablePathMetadata::from_metadata(&fs::symlink_metadata(self.path(path))?);
        metadata.uid = self.owners.get(path).copied().unwrap_or(0);
        Ok(metadata)
    }

    fn read_link(&self, path: &Path) -> io::Result<PathBuf> {
        fs::read_link(self.path(path))
    }

    fn immutable_owner(&self, uid: u32) -> bool {
        uid == 0
    }
}

#[test]
fn the_controller_keeps_its_existing_trust_diagnostic() {
    let mut tree = Tree::new();
    tree.executable("/user/tool");
    tree.owners.insert(PathBuf::from("/user"), 1000);
    let error = verify_stable_system_path_with(
        &tree,
        Path::new("/user/tool"),
        "fixture",
        StableSystemEntryKind::Executable,
    )
    .unwrap_err();
    assert_eq!(
        error.to_string(),
        "fixture path component /user is owned by mutable UID 1000, not root"
    );
}

#[test]
fn ubuntu_paths_and_helper_preference_stay_unchanged() {
    let tree = Tree::new();
    tree.executable(RUNUSER_PATH);
    tree.executable(APPARMOR_PARSER_PATH);
    for path in DOCUMENT_PORTAL {
        tree.executable(path);
    }
    assert_eq!(
        tree.helper(DOCUMENT_PORTAL).unwrap(),
        Path::new(DOCUMENT_PORTAL[0])
    );
    assert_eq!(tree.resolve(RUNUSER_PATH).unwrap(), Path::new(RUNUSER_PATH));
    assert_eq!(
        tree.resolve(APPARMOR_PARSER_PATH).unwrap(),
        Path::new(APPARMOR_PARSER_PATH)
    );
}

#[test]
fn merged_sbin_resolves_both_fixed_names_to_bin() {
    let tree = Tree::new();
    tree.executable("/usr/bin/runuser");
    tree.executable("/usr/bin/apparmor_parser");
    tree.link("/usr/sbin", "bin");
    assert_eq!(
        tree.resolve(RUNUSER_PATH).unwrap(),
        Path::new("/usr/bin/runuser")
    );
    assert_eq!(
        tree.resolve(APPARMOR_PARSER_PATH).unwrap(),
        Path::new("/usr/bin/apparmor_parser")
    );
    assert!(verify_stable_system_path_with(
        &tree,
        Path::new(RUNUSER_PATH),
        "strict installed artifact",
        StableSystemEntryKind::Executable
    )
    .is_err());
}

#[test]
fn helpers_can_exist_only_under_lib() {
    let tree = Tree::new();
    tree.executable(DOCUMENT_PORTAL[1]);
    assert_eq!(
        tree.helper(DOCUMENT_PORTAL).unwrap(),
        Path::new(DOCUMENT_PORTAL[1])
    );
}

#[test]
fn missing_candidates_beyond_a_trusted_directory_alias_allow_fallback() {
    let tree = Tree::new();
    tree.executable("/system/usr/lib/xdg-document-portal");
    tree.link("/usr", "/system/usr");
    assert_eq!(
        tree.helper(DOCUMENT_PORTAL).unwrap(),
        Path::new("/system/usr/lib/xdg-document-portal")
    );
}

#[test]
fn shell_alias_and_setpriv_keep_the_existing_resolved_files() {
    let tree = Tree::new();
    tree.executable("/usr/bin/dash");
    tree.executable("/usr/bin/setpriv");
    tree.link("/bin", "usr/bin");
    tree.link("/usr/bin/sh", "dash");
    assert_eq!(tree.resolve("/bin/sh").unwrap(), Path::new("/usr/bin/dash"));
    assert_eq!(
        tree.resolve("/usr/bin/setpriv").unwrap(),
        Path::new("/usr/bin/setpriv")
    );
}

#[test]
fn each_symlink_owner_is_checked_even_when_its_target_is_trusted() {
    let mut tree = Tree::new();
    tree.executable("/usr/bin/tool");
    tree.link("/usr/sbin", "bin");
    tree.owners.insert(PathBuf::from("/usr/sbin"), 1000);
    assert!(tree
        .resolve("/usr/sbin/tool")
        .unwrap_err()
        .to_string()
        .contains("mutable UID 1000"));
}

#[test]
fn every_parent_and_target_directory_must_be_immutable() {
    for path in ["/", "/usr", "/usr/bin", "/helpers"] {
        for mutable_owner in [true, false] {
            let mut tree = Tree::new();
            tree.executable("/usr/bin/tool");
            tree.link("/helpers/tool", "/usr/bin/tool");
            if mutable_owner {
                tree.owners.insert(PathBuf::from(path), 1000);
            } else {
                tree.mode(path, 0o775);
            }
            assert!(
                tree.resolve("/helpers/tool").is_err(),
                "accepted mutable {path}"
            );
        }
    }
    let tree = Tree::new();
    tree.executable("/usr/bin/tool");
    tree.link("/tmp/tool", "/usr/bin/tool");
    tree.mode("/tmp", 0o1777);
    assert!(tree.resolve("/tmp/tool").is_err());
}

#[test]
fn relative_targets_are_walked_before_parent_components_are_collapsed() {
    let tree = Tree::new();
    tree.executable("/usr/bin/tool");
    tree.link("/usr/sbin/tool", "../bin/tool");
    assert_eq!(
        tree.resolve("/usr/sbin/tool").unwrap(),
        Path::new("/usr/bin/tool")
    );
    tree.directory("/usr/mutable", 0o777);
    fs::remove_file(tree.path(Path::new("/usr/sbin/tool"))).unwrap();
    tree.link("/usr/sbin/tool", "../mutable/../bin/tool");
    tree.mode("/usr/mutable", 0o777);
    assert!(tree.resolve("/usr/sbin/tool").is_err());
}

#[test]
fn loops_and_dangling_links_are_refused() {
    let tree = Tree::new();
    tree.link("/usr/bin/first", "second");
    tree.link("/usr/bin/second", "first");
    assert!(tree
        .resolve("/usr/bin/first")
        .unwrap_err()
        .to_string()
        .contains("too many symlinks"));
    tree.link("/usr/bin/missing", "absent");
    assert!(tree.resolve("/usr/bin/missing").is_err());
}

#[test]
fn an_unsafe_preferred_helper_cannot_be_hidden_by_fallback() {
    let tree = Tree::new();
    for path in DOCUMENT_PORTAL {
        tree.executable(path);
    }
    tree.mode(DOCUMENT_PORTAL[0], 0o777);
    assert!(tree.helper(DOCUMENT_PORTAL).is_err());
    tree.mode(DOCUMENT_PORTAL[0], 0o644);
    assert!(tree.helper(DOCUMENT_PORTAL).is_err());
}

#[test]
fn missing_helpers_name_every_attempted_location() {
    let tree = Tree::new();
    let error = tree.helper(DOCUMENT_PORTAL).unwrap_err().to_string();
    for path in DOCUMENT_PORTAL {
        assert!(error.contains(path));
    }
    assert!(tree.resolve("usr/bin/tool").is_err());
    assert!(tree.resolve("/usr/../bin/tool").is_err());
}

#[test]
fn pure_selection_stops_at_success_or_verification_failure() {
    let candidates = ["/first", "/second", "/third"];
    let mut tried = Vec::new();
    let selected = first_verified_path(&candidates, |path| {
        tried.push(path.to_owned());
        Ok((path == Path::new("/second")).then(|| PathBuf::from("/resolved")))
    })
    .unwrap();
    assert_eq!(selected, Path::new("/resolved"));
    assert_eq!(tried, [PathBuf::from("/first"), PathBuf::from("/second")]);
    tried.clear();
    assert!(first_verified_path(&candidates, |path| {
        tried.push(path.to_owned());
        bail!("unsafe entry")
    })
    .is_err());
    assert_eq!(tried, [PathBuf::from("/first")]);
}
