use super::*;
use std::os::unix::fs::{symlink, PermissionsExt};

fn owner(uid: u32) -> bool {
    uid == unsafe { libc::geteuid() }
}
fn root(path: &Path) -> Root<'_> {
    Root { path, owner }
}
fn write(root: &Root<'_>, path: &str, bytes: impl AsRef<[u8]>) {
    let path = root.at(path).unwrap();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    seeddesk_atomic_file::write(path, bytes).unwrap();
}
fn printed(root: &Root<'_>) -> String {
    let mut output = Vec::new();
    scan(root, &mut output, &mut |_| Ok(String::new()));
    String::from_utf8(output).unwrap()
}

#[test]
fn policy_soft_unit_and_remembered_observations_are_kept_and_never_claim_authority() {
    let tmp = tempfile::tempdir().unwrap();
    let root = root(tmp.path());
    for (path, text) in [
        ("/etc/pam.d/another", "auth include seeddesk-unlock\n"),
        ("/etc/polkit-1/rules.d/another.rules", "org.seeddesk.restart\n"),
        ("/etc/apparmor.d/another", "include seeddesk-userns\n"),
        ("/etc/systemd/system/other.service", "[Unit]\nWants=seeddesk-launcher.socket\nAfter=seeddesk-launcher.socket\nRequires=seeddesk-login@fixture.service\n"),
        ("/etc/passwd", "fixture:x:1000:1000::/home/fixture:/bin/sh\n"),
        ("/home/fixture/.dmrc", "[Desktop]\nSession=seeddesk\n"),
        ("/var/lib/AccountsService/users/fixture", "XSession=seeddesk\n"),
        ("/etc/sddm.conf", "[Autologin]\nUser=\nSession=seeddesk.desktop\n"),
        ("/etc/greetd/config.toml", "[default_session]\ncommand='seeddesk'\n"),
        ("/var/lib/sddm/state.conf", "[Last]\nSession=seeddesk.desktop\n"),
    ] { write(&root, path, text); }
    let output = printed(&root);
    for needle in [
        "seeddesk-unlock",
        "org.seeddesk.restart",
        "seeddesk-userns",
        " in Wants",
        " in After",
        ".dmrc remembers",
        "/var/lib/AccountsService/users/fixture remembers",
        "SDDM's effective Autologin Session",
        "config.toml selects SeedDesk in command",
        "remembers SeedDesk for SDDM",
    ] {
        assert!(output.contains(needle), "missing {needle}: {output}");
    }
    assert!(!output.contains(" in Requires"));
    assert!(output.contains("never authorize root removal"));
    assert!(!output.contains("Cannot proceed"));
    assert!(root.at("/home/fixture/.dmrc").unwrap().exists());
}

#[test]
fn unreadable_unsafe_malformed_and_oversized_sources_are_explicitly_incomplete() {
    let tmp = tempfile::tempdir().unwrap();
    let root = root(tmp.path());
    write(&root, "/etc/pam.d/invalid", [0xff]);
    write(
        &root,
        "/etc/pam.d/large",
        vec![b'x'; CONFIG_LIMIT as usize + 1],
    );
    write(&root, "/outside", "seeddesk-unlock\n");
    symlink(
        root.at("/outside").unwrap(),
        root.at("/etc/pam.d/linked").unwrap(),
    )
    .unwrap();
    write(
        &root,
        "/etc/passwd",
        "malformed\nfixture:x:1000:1000::/home/fixture:/bin/sh\n",
    );
    write(&root, "/home/fixture/.dmrc", "not a session record\n");
    let denied = root.at("/etc/pam.d/denied").unwrap();
    write(&root, "/etc/pam.d/denied", "seeddesk-unlock\n");
    fs::set_permissions(&denied, fs::Permissions::from_mode(0o0)).unwrap();
    let output = printed(&root);
    fs::set_permissions(&denied, fs::Permissions::from_mode(0o600)).unwrap();
    for path in [
        "/etc/pam.d/invalid",
        "/etc/pam.d/large",
        "/etc/pam.d/linked",
        "/etc/pam.d/denied",
        "/etc/passwd",
        "/home/fixture/.dmrc",
    ] {
        assert!(
            output.contains(&format!("Could not check {path}")),
            "{output}"
        );
    }
    assert!(output.contains("This source is incomplete"));
    assert!(!output.contains("/outside refers"));
}

#[test]
fn traversal_and_terminal_output_stop_at_their_budgets() {
    let tmp = tempfile::tempdir().unwrap();
    let root = root(tmp.path());
    for name in ["a", "b", "c"] {
        write(&root, &format!("/etc/pam.d/{name}"), "seeddesk-unlock\n");
    }
    let mut output = Vec::new();
    let mut scanner = Scan {
        root: &root,
        output: &mut output,
        entries: 2,
        bytes: OUTPUT_LIMIT,
        stopped: false,
    };
    let mut paths = Vec::new();
    assert!(scanner
        .walk("/etc/pam.d", &mut paths)
        .unwrap_err()
        .to_string()
        .contains("inspection limit"));
    assert_eq!(scanner.entries, 0);
    scanner.bytes = 8;
    scanner.emit("long observation that cannot fit");
    scanner.emit("ignored");
    assert!(scanner.stopped);
    assert_eq!(output, INCOMPLETE.as_bytes());
    let deep = format!("/home/{}choice", "nested/".repeat(48));
    write(&root, &deep, "Session=seeddesk\n");
    let mut output = Vec::new();
    let mut scanner = Scan {
        root: &root,
        output: &mut output,
        entries: ENTRY_LIMIT,
        bytes: OUTPUT_LIMIT,
        stopped: false,
    };
    scanner.remembered(&deep);
    assert!(String::from_utf8(output).unwrap().contains("depth limit"));
}

#[test]
fn unit_inspection_and_alias_resolution_share_the_entry_budget() {
    let tmp = tempfile::tempdir().unwrap();
    let root = root(tmp.path());
    let target = "/usr/lib/systemd/system/vendor.service";
    let alias = "/etc/systemd/system/alias.service";
    write(&root, target, "[Unit]\nWants=seeddesk-launcher.socket\n");
    fs::create_dir_all(root.at("/etc/systemd/system").unwrap()).unwrap();
    symlink(target, root.at(alias).unwrap()).unwrap();
    for (path, entries) in [(target, 0), (alias, 3)] {
        let mut output = Vec::new();
        let mut scanner = Scan {
            root: &root,
            output: &mut output,
            entries,
            bytes: OUTPUT_LIMIT,
            stopped: false,
        };
        let error = scanner.unit(path).unwrap_err();
        assert!(error.to_string().contains("8192-entry inspection limit"));
        assert_eq!(scanner.entries, 0);
        scanner.incomplete(path, &error);
        let output = String::from_utf8(output).unwrap();
        assert!(output.contains("This source is incomplete"), "{output}");
        assert!(!output.contains(" in Wants"), "{output}");
    }
    // The same protected alias is readable when the common budget allows it.
    let output = printed(&root);
    assert!(
        output.contains(&format!("{alias} names SeedDesk")),
        "{output}"
    );
}

#[test]
fn shallow_unit_aliases_cannot_bypass_the_target_depth_limit() {
    for merged_usr in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let root = root(tmp.path());
        let deep = format!(
            "/usr/lib/systemd/system/{}vendor.service",
            "nested/".repeat(42)
        );
        assert_eq!(Path::new(&deep).components().count(), 48);
        write(&root, &deep, "[Unit]\nWants=seeddesk-launcher.socket\n");
        let target = if merged_usr {
            symlink("usr/lib", root.at("/lib").unwrap()).unwrap();
            deep.replacen("/usr/lib/", "/lib/", 1)
        } else {
            deep.clone()
        };
        let alias = "/etc/systemd/system/shallow.service";
        fs::create_dir_all(root.at("/etc/systemd/system").unwrap()).unwrap();
        symlink(&target, root.at(alias).unwrap()).unwrap();
        // Prove the fixture is protected and the authoritative resolver keeps
        // its existing behavior, even across the /lib compatibility link.
        let Some(syntax::UnitConfig::Text(text)) = syntax::unit_text(&root, alias).unwrap() else {
            panic!("the protected target was not read");
        };
        assert!(text.contains("Wants=seeddesk-launcher.socket"));
        let mut output = Vec::new();
        let mut scanner = Scan {
            root: &root,
            output: &mut output,
            entries: ENTRY_LIMIT,
            bytes: OUTPUT_LIMIT,
            stopped: false,
        };
        let error = scanner.unit(alias).unwrap_err();
        assert!(error.to_string().contains("depth limit"), "{error:#}");
        scanner.incomplete(alias, &error);
        let output = String::from_utf8(output).unwrap();
        assert!(output.contains("This source is incomplete"), "{output}");
        assert!(!output.contains(" in Wants"), "{output}");
    }
}

#[test]
fn terminal_controls_are_escaped_and_missing_sources_are_absent() {
    let tmp = tempfile::tempdir().unwrap();
    let root = root(tmp.path());
    write(
        &root,
        "/etc/pam.d/spoof\nApply this uninstall plan?",
        "seeddesk-unlock\n",
    );
    let output = printed(&root);
    assert!(output.contains("spoof\\nApply"));
    assert!(!output.contains("Could not check"), "{output}");
}

#[test]
fn manager_errors_are_incomplete_and_indirect_references_remain_advice() {
    let tmp = tempfile::tempdir().unwrap();
    let root = root(tmp.path());
    let mut output = Vec::new();
    scan(&root, &mut output, &mut |args| match args[0] {
        "list-units" => Ok(String::new()),
        "list-dependencies" => Ok("basic.target\nother.service\n".to_owned()),
        "show" if args.last() == Some(&"other.service") => anyhow::bail!("permission denied"),
        "show" => Ok("Requires=sockets.target\n".to_owned()),
        _ => unreachable!(),
    });
    let output = String::from_utf8(output).unwrap();
    assert!(output.contains("indirect reference is harmless"));
    assert!(output.contains("Could not check systemd reverse dependencies"));
    assert!(output.contains("permission denied"));
}
