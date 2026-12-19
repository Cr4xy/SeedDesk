use super::*;
use std::{collections::BTreeMap, os::unix::fs::symlink};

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
        seeddesk_atomic_file::write(&path, b"fixture executable").unwrap();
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

    fn helper(&self, executable: SystemExecutable) -> Result<PathBuf> {
        first_verified_path(executable.candidates, |path| {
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
fn broker_and_controller_keep_their_existing_trust_diagnostics() {
    let mut tree = Tree::new();
    tree.executable("/user/tool");
    tree.owners.insert(PathBuf::from("/user"), 1000);
    for (messages, expected) in [
        (
            VerificationMessages::Controller,
            "fixture path component /user is owned by mutable UID 1000, not root",
        ),
        (
            VerificationMessages::Broker,
            "system application \"fixture\" path component /user must be a non-symlink owned by root and not writable by group or other",
        ),
    ] {
        let error = verify_stable_system_path_with_messages(
            &tree,
            Path::new("/user/tool"),
            "fixture",
            StableSystemEntryKind::Executable,
            messages,
        )
        .unwrap_err();
        assert_eq!(error.to_string(), expected);
    }
}

#[test]
fn ubuntu_paths_and_helper_preference_stay_unchanged() {
    let tree = Tree::new();
    tree.executable(RUNUSER_PATH);
    tree.executable(APPARMOR_PARSER_PATH);
    for (executable, ubuntu_path) in [
        (UDISKS_DAEMON, "/usr/libexec/udisks2/udisksd"),
        (DOCUMENT_PORTAL, "/usr/libexec/xdg-document-portal"),
        (PERMISSION_STORE, "/usr/libexec/xdg-permission-store"),
    ] {
        for path in executable.candidates {
            tree.executable(path);
        }
        assert_eq!(tree.helper(executable).unwrap(), Path::new(ubuntu_path));
    }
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
    for executable in [UDISKS_DAEMON, DOCUMENT_PORTAL, PERMISSION_STORE] {
        tree.executable(executable.candidates[1]);
        assert_eq!(
            tree.helper(executable).unwrap(),
            Path::new(executable.candidates[1])
        );
    }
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
    for path in DOCUMENT_PORTAL.candidates {
        tree.executable(path);
    }
    tree.mode(DOCUMENT_PORTAL.candidates[0], 0o777);
    assert!(tree.helper(DOCUMENT_PORTAL).is_err());
    tree.mode(DOCUMENT_PORTAL.candidates[0], 0o644);
    assert!(tree.helper(DOCUMENT_PORTAL).is_err());
}

#[test]
fn missing_helpers_name_every_attempted_location() {
    let tree = Tree::new();
    let error = tree.helper(DOCUMENT_PORTAL).unwrap_err().to_string();
    for path in DOCUMENT_PORTAL.candidates {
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

fn polkit_pam(tree: &impl SystemFilesystem) -> Result<PathBuf> {
    first_verified_path(POLKIT_PAM.candidates, |path| {
        resolved_system_path_with(tree, path, "polkit PAM", StableSystemEntryKind::RegularFile)
    })
}

fn pam_file(tree: &Tree, path: &str) {
    tree.executable(path);
    tree.mode(path, 0o644);
}

#[test]
fn the_effective_polkit_pam_uses_administrator_before_vendor_and_only_absence_falls_through() {
    let [administrator, vendor] = POLKIT_PAM.candidates else {
        panic!("two PAM locations")
    };
    for (admin, shipped, expected) in [
        (true, false, Some(administrator)),
        (false, true, Some(vendor)),
        (true, true, Some(administrator)),
        (false, false, None),
    ] {
        let tree = Tree::new();
        if admin {
            pam_file(&tree, administrator);
        }
        if shipped {
            pam_file(&tree, vendor);
        }
        match expected {
            Some(path) => assert_eq!(polkit_pam(&tree).unwrap(), Path::new(path)),
            None => {
                let error = polkit_pam(&tree).unwrap_err().to_string();
                assert!(
                    error.contains(administrator) && error.contains(vendor),
                    "{error}"
                );
            }
        }
    }
}

#[test]
fn protected_polkit_pam_aliases_use_the_existing_trusted_walk() {
    for preferred in POLKIT_PAM.candidates {
        let tree = Tree::new();
        pam_file(&tree, "/trusted/pam-policy");
        tree.link(preferred, "/trusted/pam-policy");
        assert_eq!(polkit_pam(&tree).unwrap(), Path::new("/trusted/pam-policy"));
    }
}

#[test]
fn an_invalid_administrator_pam_override_is_never_hidden_by_the_vendor_file() {
    let administrator = POLKIT_PAM.candidates[0];
    for defect in [
        "owner",
        "writable",
        "parent-owner",
        "parent-writable",
        "dangling",
        "cycle",
        "directory",
        "fifo",
    ] {
        let mut tree = Tree::new();
        pam_file(&tree, POLKIT_PAM.candidates[1]);
        match defect {
            "dangling" => tree.link(administrator, "/absent/policy"),
            "cycle" => tree.link(administrator, "polkit-1"),
            "directory" => tree.directory(administrator, 0o755),
            "fifo" => {
                tree.directory("/etc/pam.d", 0o755);
                let path = std::ffi::CString::new(
                    tree.path(Path::new(administrator))
                        .as_os_str()
                        .as_encoded_bytes(),
                )
                .unwrap();
                // SAFETY: a valid owned fixture path and an ordinary mode.
                assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o644) }, 0);
            }
            _ => {
                pam_file(&tree, administrator);
                match defect {
                    "owner" => {
                        tree.owners.insert(PathBuf::from(administrator), 1000);
                    }
                    "writable" => tree.mode(administrator, 0o666),
                    "parent-owner" => {
                        tree.owners.insert(PathBuf::from("/etc/pam.d"), 1000);
                    }
                    "parent-writable" => tree.mode("/etc/pam.d", 0o777),
                    _ => unreachable!(),
                }
            }
        }
        assert!(
            polkit_pam(&tree).is_err(),
            "{defect} administrator override"
        );
    }
    struct Unreadable(Tree);
    impl SystemFilesystem for Unreadable {
        fn metadata(&self, path: &Path) -> io::Result<StablePathMetadata> {
            if path == Path::new(POLKIT_PAM.candidates[0]) {
                Err(io::Error::from(io::ErrorKind::PermissionDenied))
            } else {
                self.0.metadata(path)
            }
        }
        fn read_link(&self, path: &Path) -> io::Result<PathBuf> {
            self.0.read_link(path)
        }
        fn immutable_owner(&self, uid: u32) -> bool {
            self.0.immutable_owner(uid)
        }
    }
    let tree = Tree::new();
    pam_file(&tree, administrator);
    pam_file(&tree, POLKIT_PAM.candidates[1]);
    assert!(polkit_pam(&Unreadable(tree)).is_err());
}

#[test]
fn gvfs_helpers_use_the_verified_noble_and_arch_locations() {
    for helper in [
        GVFS_DAEMON,
        GVFS_FUSE,
        GVFS_MTP,
        GVFS_GPHOTO2,
        GVFS_SMB,
        GVFS_DAV,
        GVFS_NFS,
        GVFS_SMB_BROWSE,
        GVFS_MTP_MONITOR,
        GVFS_GPHOTO2_MONITOR,
    ] {
        let tree = Tree::new();
        tree.executable(helper.candidates[1]);
        assert_eq!(
            tree.helper(helper).unwrap(),
            Path::new(helper.candidates[1])
        );
        tree.executable(helper.candidates[0]);
        assert_eq!(
            tree.helper(helper).unwrap(),
            Path::new(helper.candidates[0])
        );
        tree.mode(helper.candidates[0], 0o777);
        assert!(
            tree.helper(helper).is_err(),
            "an unsafe preferred helper must stop resolution"
        );
    }
}

#[test]
fn gvfs_modules_are_regular_protected_files_with_the_same_precedence() {
    for module in [GVFS_DBUS_MODULE, GVFS_REMOTE_VOLUME_MONITOR_MODULE] {
        let tree = Tree::new();
        let probe = || {
            first_verified_path(module.candidates, |path| {
                resolved_system_path_with(
                    &tree,
                    path,
                    "GIO module",
                    StableSystemEntryKind::RegularFile,
                )
            })
        };
        tree.executable(module.candidates[1]);
        tree.mode(module.candidates[1], 0o644);
        assert_eq!(probe().unwrap(), Path::new(module.candidates[1]));
        tree.executable(module.candidates[0]);
        tree.mode(module.candidates[0], 0o644);
        assert_eq!(probe().unwrap(), Path::new(module.candidates[0]));
        tree.mode(module.candidates[0], 0o666);
        assert!(
            probe().is_err(),
            "an unsafe preferred module must stop resolution"
        );
    }
}

#[test]
fn gvfs_modules_resolve_in_the_recorded_lib64_layout_and_arch_keeps_lib() {
    // Fedora 44's packages install both modules only below
    // /usr/lib64/gio/modules; Arch's /usr/lib64 is a link to lib.
    for (module, recorded) in [
        (GVFS_DBUS_MODULE, "/usr/lib64/gio/modules/libgvfsdbus.so"),
        (
            GVFS_REMOTE_VOLUME_MONITOR_MODULE,
            "/usr/lib64/gio/modules/libgioremote-volume-monitor.so",
        ),
    ] {
        let probe = |tree: &Tree| {
            first_verified_path(module.candidates, |path| {
                resolved_system_path_with(
                    tree,
                    path,
                    "GIO module",
                    StableSystemEntryKind::RegularFile,
                )
            })
        };
        let fedora = Tree::new();
        fedora.directory("/usr/lib", 0o755);
        fedora.executable(recorded);
        fedora.mode(recorded, 0o644);
        assert_eq!(probe(&fedora).unwrap(), Path::new(recorded));
        fedora.mode(recorded, 0o666);
        assert!(probe(&fedora).is_err(), "an unsafe module must be refused");

        let arch = Tree::new();
        let vendor = module.candidates[1];
        arch.executable(vendor);
        arch.mode(vendor, 0o644);
        arch.link("/usr/lib64", "lib");
        assert_eq!(probe(&arch).unwrap(), Path::new(vendor));
    }
}
