use super::*;

const FIRST_BUILD: &str = "1111111111111111111111111111111111111111";
const SECOND_BUILD: &str = "2222222222222222222222222222222222222222";

fn fixture_owner(uid: u32) -> bool {
    uid == unsafe { libc::geteuid() }
}
fn installer(root: &Path, build: &str) -> Installer {
    Installer::with_owner(root, build, fixture_owner).unwrap()
}
fn object(root: &Path, absolute: &str) -> PathBuf {
    root.join(absolute.strip_prefix('/').unwrap())
}
fn record(root: &Path) -> InstallRecord {
    serde_json::from_slice(&fs::read(object(root, RECORD_PATH)).unwrap()).unwrap()
}
fn install(root: &Path, build: &str) {
    let _installation = installer(root, build);
}
#[test]
fn damaged_record_is_preserved_and_creation_is_never_claimed_after_recovery() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    install(root, FIRST_BUILD);
    let path = object(root, RECORD_PATH);
    seeddesk_atomic_file::write(&path, b"not json").unwrap();
    verify_existing_with_owner(root, fixture_owner).unwrap();
    install(root, SECOND_BUILD);
    let backups: Vec<_> = fs::read_dir(path.parent().unwrap())
        .unwrap()
        .map(|item| item.unwrap().path())
        .filter(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(CORRUPT_PREFIX)
        })
        .collect();
    assert_eq!(backups.len(), 1);
    assert_eq!(fs::read(&backups[0]).unwrap(), b"not json");
    for entry in record(root).entries.values() {
        assert_eq!(entry.origin, Origin::PredatesRecord);
    }
    // Losing the rebuilt record too still cannot restore creation provenance.
    fs::remove_file(&path).unwrap();
    install(root, FIRST_BUILD);
    for entry in record(root).entries.values() {
        assert_eq!(entry.origin, Origin::PredatesRecord);
    }
}

#[test]
fn newer_record_is_not_interpreted_or_replaced_and_unknown_v1_fields_are_ignored() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    install(root, FIRST_BUILD);
    let path = object(root, RECORD_PATH);
    let newer = br#"{"version":2,"entries":"a different format","new_information":true}"#;
    seeddesk_atomic_file::write(&path, newer).unwrap();
    verify_existing_with_owner(root, fixture_owner).unwrap();
    install(root, SECOND_BUILD);
    assert_eq!(fs::read(&path).unwrap(), newer);
    let mut value = serde_json::to_value(empty_record()).unwrap();
    value["unknown"] = true.into();
    value["entries"]["/future/entry"] = serde_json::json!({"origin":"predates_record","state":"complete","sha256":null,"build":FIRST_BUILD,"extra":123});
    seeddesk_atomic_file::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    install(root, SECOND_BUILD);
    assert!(record(root).entries.contains_key("/future/entry"));
}

#[test]
fn removable_persistent_inventory_is_rejected_instead_of_panicking() {
    let entry = Entry {
        path: "/etc/future",
        description: "test",
        kind: Kind::OwnedDropIn,
        survives_reboot: true,
        removal: Removal::Remove,
        dependents: "",
        installation: Installation::Inventory,
    };
    assert!(validate_entries(&[entry]).is_err());
    validate_entries(FOOTPRINT).unwrap();
    let backlight = FOOTPRINT
        .iter()
        .find(|entry| entry.path.contains("/backlight/"))
        .unwrap();
    assert_eq!(backlight.removal, Removal::NeverUndo);
    assert!(backlight.survives_reboot);
    assert!(FOOTPRINT
        .iter()
        .any(|entry| entry.path == "/run/seeddesk-filesystems/<uid>"));
}

#[test]
fn footprint_preflight_is_read_only_on_an_empty_root() {
    let temporary = tempfile::tempdir().unwrap();
    verify_existing_with_owner(temporary.path(), fixture_owner).unwrap();
    assert_eq!(fs::read_dir(temporary.path()).unwrap().count(), 0);
}

const PAM_STACK: &str = "auth required pam_deny.so\naccount required pam_deny.so\n";
fn pam_stacks(root: &Path) {
    fs::create_dir_all(object(root, "/etc/pam.d")).unwrap();
    seeddesk_atomic_file::write(
        object(root, "/etc/os-release"),
        "ID=ubuntu\nVERSION_ID=24.04\n",
    )
    .unwrap();
    for name in ["common-auth", "common-account"] {
        seeddesk_atomic_file::write(object(root, &format!("/etc/pam.d/{name}")), PAM_STACK)
            .unwrap();
    }
}

#[test]
fn launch_install_step_maintains_pam_and_leaves_overrides_untouched() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    pam_stacks(root);
    let installation = installer(root, FIRST_BUILD);
    installation.install_unlock_policy().unwrap();
    let private = object(root, seeddesk::authentication::PRIVATE_PAM_SERVICE_PATH);
    let default = fs::read(&private).unwrap();
    seeddesk_atomic_file::write(&private, b"old private default").unwrap();
    installation.install_unlock_policy().unwrap();
    assert_eq!(fs::read(&private).unwrap(), default);
    let override_path = object(root, seeddesk::authentication::PAM_SERVICE_PATH);
    seeddesk_atomic_file::write(&override_path, PAM_STACK).unwrap();
    fs::set_permissions(&override_path, fs::Permissions::from_mode(0o644)).unwrap();
    seeddesk_atomic_file::write(&private, b"keep private while overridden").unwrap();
    installation.install_unlock_policy().unwrap();
    assert_eq!(fs::read_to_string(&override_path).unwrap(), PAM_STACK);
    assert_eq!(
        fs::read(&private).unwrap(),
        b"keep private while overridden"
    );
}

#[test]
fn repeated_record_damage_keeps_bounded_backups_without_discarding_evidence() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for _ in 0..MAX_CORRUPT_RECORD_BACKUPS + 2 {
        let _installer = installer(root, FIRST_BUILD);
        seeddesk_atomic_file::write(object(root, RECORD_PATH), b"damaged record").unwrap();
        fs::set_permissions(object(root, RECORD_PATH), fs::Permissions::from_mode(0o600)).unwrap();
    }
    assert_eq!(
        fs::read_dir(object(root, private_root().unwrap().path))
            .unwrap()
            .filter(|entry| entry
                .as_ref()
                .unwrap()
                .file_name()
                .as_encoded_bytes()
                .starts_with(CORRUPT_PREFIX.as_bytes()))
            .count(),
        MAX_CORRUPT_RECORD_BACKUPS
    );
    assert_eq!(
        fs::read(object(root, RECORD_PATH)).unwrap(),
        b"damaged record"
    );
}

#[test]
fn damaged_dependency_provenance_never_blocks_or_changes_controller_installation() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    let path = object(root, "/var/lib/seeddesk/host-dependency-packages-v1.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    seeddesk_atomic_file::write(&path, b"damaged advisory evidence").unwrap();
    install(root, FIRST_BUILD);
    assert_eq!(fs::read(path).unwrap(), b"damaged advisory evidence");
    assert!(!record(root)
        .entries
        .contains_key("/var/lib/seeddesk/host-dependency-packages-v1.json"));
}

#[test]
fn exported_installation_footprint_is_the_compiled_table() {
    let exported = installation_footprint();
    assert_eq!(exported["schema"], 1);
    let entries = exported["entries"].as_array().unwrap();
    assert_eq!(entries.len(), FOOTPRINT.len());
    for (row, entry) in entries.iter().zip(FOOTPRINT) {
        assert_eq!(row["path"], entry.path);
        assert_eq!(row["description"], entry.description);
        assert_eq!(row["kind"], serde_json::to_value(entry.kind).unwrap());
        assert_eq!(row["removal"], serde_json::to_value(entry.removal).unwrap());
        assert_eq!(row["survives_reboot"], entry.survives_reboot);
        assert_eq!(row["dependents"], entry.dependents);
        if matches!(entry.installation, Installation::Recorded) {
            assert_eq!(row["type"], "file");
            assert_eq!(row["mode"], "0644");
        }
    }
}
