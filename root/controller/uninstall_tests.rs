#[path = "uninstall_fixture.rs"]
pub(super) mod fixture;

use super::*;
use fixture::{
    assert_recorded_hardware_fix_drop_ins_behavior, assert_symlink_replacement_never_traversed,
    hardware_fix_record, plan_row, root_any_owner, write, write_files, write_hardware_fix_record,
    InactiveHost,
};
use std::os::unix::fs::symlink;

#[test]
fn removal_unlinks_a_nested_tree_deepest_first_and_records_each_unlink() {
    let tmp = tempfile::tempdir().unwrap();
    write_files(
        &root_any_owner(tmp.path()),
        &[("/tree/inner/leaf", b"leaf"), ("/tree/top", b"top")],
    );
    let parent = File::open(tmp.path()).unwrap();
    let mut removed = Vec::new();
    remove_at(&parent, std::ffi::OsStr::new("tree"), "/tree", &mut removed).unwrap();
    assert_eq!(
        removed,
        ["/tree/inner/leaf", "/tree/inner", "/tree/top", "/tree"]
    );
    assert!(!tmp.path().join("tree").exists());
}

#[test]
fn removal_of_an_absent_name_succeeds_without_recording_it() {
    let tmp = tempfile::tempdir().unwrap();
    let parent = File::open(tmp.path()).unwrap();
    let mut removed = Vec::new();
    remove_at(
        &parent,
        std::ffi::OsStr::new("absent"),
        "/absent",
        &mut removed,
    )
    .unwrap();
    assert!(removed.is_empty());
}

#[test]
fn a_linked_leaf_is_unlinked_without_following_it() {
    let tmp = tempfile::tempdir().unwrap();
    write(&root_any_owner(tmp.path()), "/outside/keep", b"untouched");
    symlink(tmp.path().join("outside"), tmp.path().join("link")).unwrap();
    let parent = File::open(tmp.path()).unwrap();
    let mut removed = Vec::new();
    remove_at(&parent, std::ffi::OsStr::new("link"), "/link", &mut removed).unwrap();
    assert_eq!(removed, ["/link"]);
    assert!(fs::symlink_metadata(tmp.path().join("link")).is_err());
    assert_eq!(
        fs::read(tmp.path().join("outside/keep")).unwrap(),
        b"untouched"
    );
}

#[test]
fn directory_replaced_by_symlink_before_open_is_never_traversed() {
    let error = assert_symlink_replacement_never_traversed();
    assert!(
        error.starts_with("cannot safely open /tree for removal: "),
        "{error}"
    );
}

#[test]
fn pinned_reads_answer_absence_and_refuse_links_and_special_files() {
    let tmp = tempfile::tempdir().unwrap();
    let r = root_any_owner(tmp.path());
    write(&r, "/etc/file", b"bytes");
    symlink(tmp.path().join("etc"), tmp.path().join("linked")).unwrap();
    symlink(tmp.path().join("etc/file"), tmp.path().join("etc/link")).unwrap();
    rustix::fs::mkfifoat(
        rustix::fs::CWD,
        tmp.path().join("etc/fifo"),
        rustix::fs::Mode::from_raw_mode(0o600),
    )
    .unwrap();

    assert!(r.directory("/etc").unwrap().is_some());
    assert!(r.directory("/missing/below").unwrap().is_none());
    assert_eq!(r.regular("/etc/file", 16).unwrap().unwrap(), b"bytes");
    assert!(r.regular("/etc/missing", 16).unwrap().is_none());
    assert!(r.regular("/missing/file", 16).unwrap().is_none());
    // A linked parent or leaf is refused rather than followed, and a FIFO
    // opens without blocking before it is refused as no regular file.
    assert!(r.directory("/linked").is_err());
    assert!(r.regular("/linked/file", 16).is_err());
    assert!(r.regular("/etc/link", 16).is_err());
    assert!(r
        .regular("/etc/fifo", 16)
        .unwrap_err()
        .to_string()
        .contains("is not a regular file"));
}

#[test]
fn display_manager_configuration_is_gdms_keyfile_not_its_scripts() {
    let tmp = tempfile::tempdir().unwrap();
    let r = root_any_owner(tmp.path());
    write_files(
        &r,
        &[
            ("/etc/X11/xinit/Xsession", b"#!/bin/sh\n"),
            ("/etc/gdm/PreSession/Default", b"#!/bin/sh\n"),
            ("/etc/gdm/custom.conf", b"[daemon]\n"),
            ("/etc/gdm3/daemon.conf", b"[daemon]\n"),
            ("/etc/lightdm/lightdm.conf", b"[Seat:*]\n"),
        ],
    );
    symlink("../X11/xinit/Xsession", tmp.path().join("etc/gdm/Xsession")).unwrap();
    let mut references = BTreeSet::new();
    let files = dependents::display_manager_files(&r, &mut references);
    assert!(references.is_empty(), "{references:?}");
    assert_eq!(
        files,
        [
            "/etc/lightdm/lightdm.conf",
            "/etc/gdm3/daemon.conf",
            "/etc/gdm/custom.conf"
        ]
    );
}

#[test]
fn recorded_hardware_fix_drop_ins_are_removed_only_while_unchanged() {
    let tmp = tempfile::tempdir().unwrap();
    assert_recorded_hardware_fix_drop_ins_behavior(&root_any_owner(tmp.path()), false);
}

#[test]
fn plan_hardware_fixes_stages_rows_atomically_and_preserves_record_when_edited() {
    let tmp = tempfile::tempdir().unwrap();
    let r = root_any_owner(tmp.path());
    let written = b"# SeedDesk hardware fix alpha\nblacklist clevo_xsm_wmi\n";
    let alpha_mod = "etc/modprobe.d/seeddesk-fix-alpha.conf";
    let alpha_udev = "etc/udev/rules.d/90-seeddesk-fix-alpha.rules";
    let beta_mod = "etc/modprobe.d/seeddesk-fix-beta.conf";
    write_files(
        &r,
        &[
            (&format!("/{alpha_mod}"), written),
            (&format!("/{alpha_udev}"), b"# administrator edit\n"),
            (&format!("/{beta_mod}"), written),
        ],
    );
    let alpha_files = [
        (alpha_mod, footprint::sha256(written)),
        (alpha_udev, footprint::sha256(b"original\n")),
    ];
    let beta_files = [(beta_mod, footprint::sha256(written))];

    // A later invalid fix must leave no partial rows or keep_fix_record mutation.
    write_hardware_fix_record(
        &r,
        &hardware_fix_record(&[
            ("alpha", &alpha_files),
            ("zeta", &[("etc/passwd", "00".to_owned())]),
        ]),
    );
    let options = Options::default();
    let mut staged = Plan::empty(&options);
    assert!(plan_hardware_fixes(&r, &options, &mut staged).is_err());
    assert!(staged.rows.is_empty());
    assert!(!staged.keep_fix_record);

    // An edited drop-in in alpha stays kept even when beta is completely unchanged,
    // and full planning retains hardware-fixes-v1.json while removing unchanged drop-ins.
    write_hardware_fix_record(
        &r,
        &hardware_fix_record(&[("alpha", &alpha_files), ("beta", &beta_files)]),
    );
    let mut host = InactiveHost;
    let full = plan(&r, &options, &mut host).unwrap();
    assert!(full.keep_fix_record);
    assert!(!plan_row(&full, footprint::HARDWARE_FIXES_RECORD).remove);
    assert!(plan_row(&full, &format!("/{alpha_mod}")).remove);
    assert!(!plan_row(&full, &format!("/{alpha_udev}")).remove);
    assert!(plan_row(&full, &format!("/{beta_mod}")).remove);

    // When every recorded drop-in is unchanged, hardware-fixes-v1.json is removable.
    write_hardware_fix_record(&r, &hardware_fix_record(&[("beta", &beta_files)]));
    let clean = plan(&r, &options, &mut host).unwrap();
    assert!(!clean.keep_fix_record);
    assert!(plan_row(&clean, footprint::HARDWARE_FIXES_RECORD).remove);
}

#[test]
fn plan_retains_ddc_runtime_state_until_package_prerm_and_reboot() {
    let tmp = tempfile::tempdir().unwrap();
    let r = root_any_owner(tmp.path());
    let ddc_dir = concat!(
        "/",
        crate::seeddesk_location!(HOST_DDC_STATE_RELATIVE_DIRECTORY)
    );
    write(&r, &format!("{ddc_dir}/grants.json"), b"{}");
    let mut host = InactiveHost;
    let planned = plan(&r, &Options::default(), &mut host).unwrap();
    let row = plan_row(&planned, ddc_dir);
    assert!(
        !row.remove,
        "{ddc_dir} must stay for package prerm and reboot"
    );
    assert!(row.reason.contains("prerm"), "{}: {}", ddc_dir, row.reason);
}

#[test]
fn inactive_gdm_alternative_keyfile_cannot_clear_active_autologin_blocker() {
    let tmp = tempfile::tempdir().unwrap();
    let r = root_any_owner(tmp.path());
    write_files(
        &r,
        &[
            (
                "/etc/gdm3/custom.conf",
                b"[daemon]\nAutomaticLoginEnable=true\nAutomaticLogin=alice\nTimedLoginEnable=true\nTimedLogin=bob\n",
            ),
            (
                "/etc/gdm3/daemon.conf",
                b"[daemon]\nAutomaticLoginEnable=false\nAutomaticLogin=\nTimedLoginEnable=false\nTimedLogin=\n",
            ),
            ("/etc/gdm/custom.conf", b"[daemon]\nAutomaticLoginEnable=true\n"),
            ("/etc/gdm/daemon.conf", b"[daemon]\nAutomaticLogin=carol\n"),
            ("/var/lib/AccountsService/users/alice", b"[User]\nSession=seeddesk\n"),
            ("/var/lib/AccountsService/users/bob", b"[User]\nSession=seeddesk\n"),
            ("/var/lib/AccountsService/users/carol", b"[User]\nSession=seeddesk\n"),
        ],
    );
    let mut host = InactiveHost;
    let references = dependents::discover(&r, &mut host).unwrap();
    let descriptions: Vec<&str> = references
        .iter()
        .filter(|reference| reference.breaking && reference.object == "session")
        .map(|reference| reference.description.as_str())
        .collect();
    for present in [
        "/var/lib/AccountsService/users/alice",
        "/var/lib/AccountsService/users/bob",
    ] {
        assert!(
            descriptions.iter().any(|text| text.contains(present)),
            "missing {present} blocker: {descriptions:?}"
        );
    }
    assert!(
        !descriptions
            .iter()
            .any(|text| text.contains("/var/lib/AccountsService/users/carol")),
        "cross-file enable/user must not combine into a blocker: {descriptions:?}"
    );
}
