use super::*;
use seeddesk_atomic_file::write;
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::process::Command;

#[test]
fn publication_handoff_protects_the_source_until_an_independent_copy_exists() {
    let temporary = tempfile::tempdir().unwrap();
    let layout = crate::locations::RuntimeLocations::test_account(
        unsafe { libc::geteuid() },
        temporary.path(),
    );
    let catalog_path = layout.resolve(crate::locations::GENERATION_CATALOG_DIRECTORY);
    fs::create_dir_all(&catalog_path).unwrap();
    let catalog = open_directory(&catalog_path).unwrap();
    // The lease starts before publication, spanning a controller process's
    // return and the later activation/promotion request.
    let lease = CatalogLease::acquire(&catalog).unwrap();
    let candidate = "a".repeat(64);
    let bundle = catalog_path.join(&candidate);
    fs::create_dir_all(bundle.join("applications")).unwrap();
    write(bundle.join("seeddesk-desktop"), b"accepted executable").unwrap();
    write(bundle.join("seeddesk-renderer"), b"accepted renderer").unwrap();
    write(bundle.join("applications/app-catalog"), b"accepted catalog").unwrap();
    for path in [
        &bundle,
        &bundle.join("applications"),
        &bundle.join("seeddesk-desktop"),
        &bundle.join("seeddesk-renderer"),
        &bundle.join("applications/app-catalog"),
    ] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o500)).unwrap();
    }
    write(
        layout.resolve(crate::locations::CANONICAL_GENERATION_PATH),
        format!("{}\n", "b".repeat(64)),
    )
    .unwrap();
    write(
        layout
            .private_root()
            .join(crate::locations::ACCOUNT_INSTALLATION_LOCK_NAME),
        b"",
    )
    .unwrap();
    let operation = temporary.path().join("launch.lock");
    write(&operation, b"").unwrap();
    let collect = |expected, busy| {
        let output = Command::new("python3").args(["-B", "-c", r#"
import sys
from pathlib import Path
sys.path.insert(0, 'scripts')
from seeddesk_locations import RuntimeLocations
from cache_maintenance import Report
from generation_bundle_cleanup import collect_bundles, LIFETIME_LOCK
assert LIFETIME_LOCK == sys.argv[5]
r = Report(True)
collect_bundles(r, RuntimeLocations(int(sys.argv[1]), Path(sys.argv[2])), Path(sys.argv[3]), lambda _: None)
assert r.removed == int(sys.argv[4]), r.result()
assert (r.unfinished == 'busy') == (sys.argv[6] == 'true'), r.result()
"#]).arg(unsafe { libc::geteuid() }.to_string()).arg(temporary.path()).arg(&operation)
            .arg(expected).arg(LOCK_NAME).arg(busy)
            .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../..")).output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    collect("0", "true");
    let snapshot = temporary.path().join("independent snapshot");
    fs::copy(bundle.join("seeddesk-desktop"), &snapshot).unwrap();
    drop(lease);
    collect("1", "false");
    assert!(!bundle.exists());
    assert_eq!(fs::read(snapshot).unwrap(), b"accepted executable");
}

#[test]
fn a_linked_lifetime_lock_never_grants_a_source_lease() {
    let root = tempfile::tempdir().unwrap();
    let catalog = open_directory(root.path()).unwrap();
    let outside = root.path().join("outside");
    write(&outside, b"preserve").unwrap();
    symlink(&outside, root.path().join(LOCK_NAME)).unwrap();
    assert!(CatalogLease::acquire(&catalog).is_err());
    fs::remove_file(root.path().join(LOCK_NAME)).unwrap();
    fs::hard_link(&outside, root.path().join(LOCK_NAME)).unwrap();
    assert!(CatalogLease::acquire(&catalog).is_err());
    assert_eq!(fs::read(outside).unwrap(), b"preserve");
}
