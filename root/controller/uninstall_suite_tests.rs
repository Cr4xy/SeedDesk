use super::tests::fixture::{
    alter_record, assert_recorded_hardware_fix_drop_ins_behavior,
    assert_symlink_replacement_never_traversed, dependency_fixtures, dpkg_fixture,
    fixture_identity, group_entry, group_fixture, hardware_fix_record, install, mkfifo_at,
    opts_disable, opts_dry_run, opts_keep_packages, opts_purge, owner, plan_row, root,
    run_with_host, run_with_tty, write_dependency_record, write_hardware_fix_record,
    DependencyModel, DnfDependencyHost, DnfHost, UninstallFixture, ACCOUNTS_FIXTURE, APT,
    DPKG_INSTALL_CLAIM, DPKG_INSTALL_CLAIM_V1, DPKG_STATUS, LAUNCHER_UNIT, PACMAN, PACMAN_CONF,
    SESSION, USER_NAMESPACE_EXEC,
};
use super::*;
use crate::native_packages::Backend;
use anyhow::bail;
use std::collections::BTreeMap;
use std::os::unix::fs::symlink;

#[test]
fn native_command_registry_preserves_verification_arguments_and_exact_environment() {
    let expected = BTreeMap::from([
        ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
        ("LC_ALL".to_owned(), "C".to_owned()),
        ("DEBIAN_FRONTEND".to_owned(), "noninteractive".to_owned()),
    ]);
    for program in [APT, PACMAN, PACMAN_CONF] {
        let mut command = packages::native_command_by(program, &[], |requested| {
            assert_eq!(requested, program);
            Ok(PathBuf::from("/usr/bin/env"))
        })
        .unwrap()
        .unwrap();
        let output = command.output().unwrap();
        assert!(output.status.success());
        let environment = String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(|line| {
                let (key, value) = line.split_once('=').unwrap();
                (key.to_owned(), value.to_owned())
            })
            .collect::<BTreeMap<_, _>>();
        assert_eq!(environment, expected);
        let command = packages::native_command_by(program, &["fixture", "--"], |_| {
            Ok(PathBuf::from("/fixture/verified"))
        })
        .unwrap()
        .unwrap();
        assert_eq!(command.get_program(), "/fixture/verified");
        assert_eq!(command.get_args().collect::<Vec<_>>(), ["fixture", "--"]);
        assert!(
            packages::native_command_by(program, &[], |_| bail!("unsafe package tool")).is_err()
        );
    }
    assert!(
        packages::native_command_by("/fixture/unrelated", &[], |_| panic!(
            "unexpected verification"
        ))
        .unwrap()
        .is_none()
    );
}

#[test]
fn install_then_uninstall_restores_the_preinstall_tree() {
    let fx = UninstallFixture::bare();
    let r = fx.root();
    // Shared parents pre-exist and must survive removal.
    fs::create_dir_all(r.at("/var/lib").unwrap()).unwrap();
    fs::create_dir_all(r.at("/run/lock").unwrap()).unwrap();
    fx.write("/etc/unrelated", b"the person's configuration");
    fixture_identity(fx.path());
    let before = fx.tree();
    install(fx.path());
    fx.write("/var/lib/seeddesk/artifact/seeddeskctl", b"controller");
    let mut host = fx.model();
    fx.assert_ok(&Options::default(), &mut host);
    assert_eq!(fx.tree(), before);
    assert_eq!(
        host.changes,
        vec![format!("{} daemon-reload", crate::SYSTEMCTL_PATH)]
    );
}

#[test]
fn package_removal_unloads_its_namespace_profile_before_payload_removal() {
    for fail in [false, true] {
        let fx = UninstallFixture::installed();
        fx.write(DPKG_STATUS, DPKG_INSTALL_CLAIM);
        footprint::check_directory(
            fx.path(),
            crate::locations::USER_NAMESPACE_DIRECTORY,
            owner,
            true,
        )
        .unwrap();
        fx.write_mode(
            USER_NAMESPACE_EXEC,
            include_bytes!("../package/userns/seeddesk-userns-exec"),
            0o755,
        );
        footprint::check_directory(fx.path(), "/etc/apparmor.d", owner, true).unwrap();
        fx.write_mode(
            crate::locations::USER_NAMESPACE_PROFILE_PATH,
            include_bytes!("../package/userns/seeddesk-host-userns"),
            0o644,
        );
        fx.write(
            "/sys/kernel/security/apparmor/profiles",
            b"seeddesk-host-userns (unconfined)\n",
        );
        let record = footprint::read_install_record(fx.path(), owner).unwrap();
        assert!(!record
            .entries
            .contains_key(crate::locations::USER_NAMESPACE_PROFILE_PATH));
        assert!(!record.entries.contains_key(USER_NAMESPACE_EXEC));
        let mut host = fx.model();
        if fail {
            host.fail = Some("--remove --skip-cache".to_owned());
        }
        let (status, _) = fx.run(&Options::default(), &mut host);
        assert_eq!(status, i32::from(fail));
        assert_eq!(
            fx.exists(crate::locations::USER_NAMESPACE_PROFILE_PATH),
            fail
        );
        assert_eq!(fx.exists(USER_NAMESPACE_EXEC), fail);
        if !fail {
            let package = host
                .changes
                .iter()
                .position(|call| call.starts_with(APT))
                .unwrap();
            let unload = host
                .changes
                .iter()
                .position(|call| call.contains("--remove --skip-cache"))
                .unwrap();
            assert!(
                package < unload,
                "the controller must leave package payload removal to the package manager"
            );
        }
    }
}

#[test]
fn default_keeps_state_disable_keeps_runtime_and_purge_removes_private_contents() {
    let crash_paths = [
        "/var/lib/seeddesk/crash-reports/report",
        "/var/lib/seeddesk/reports/report",
        "/var/lib/seeddesk/application-crashes/report",
    ];
    for (options, keeps_runtime, keeps_state) in [
        (Options::default(), false, true),
        (opts_disable(), true, true),
        (opts_purge(), false, false),
    ] {
        let fx = UninstallFixture::installed();
        let runtime = crate::locations::HOST_SESSION_RECORD_PATH;
        fx.write_mode(runtime, b"leftover", 0o600);
        fx.write_files(&[
            ("/var/lib/seeddesk/state/desktop", b"state"),
            ("/var/lib/seeddesk/performance/history.jsonl", b"history"),
        ]);
        for path in crash_paths {
            fx.write(path, b"crash");
        }
        assert_eq!(fx.run_fresh(&options).0, 0);
        assert_eq!(fx.at_exists(runtime), keeps_runtime);
        assert_eq!(
            fx.at_exists("/var/lib/seeddesk/performance/history.jsonl"),
            keeps_state
        );
        assert_eq!(fx.at_exists("/var/lib/seeddesk/state/desktop"), keeps_state);
        for path in crash_paths {
            assert_eq!(fx.at_exists(path), keeps_state);
        }
        assert!(!fx.at_exists(SESSION));
        assert_eq!(fx.at_exists(RECORD_PATH), keeps_runtime);
    }
}

#[test]
fn breaking_dependency_refuses_without_any_change_loaded_and_unloaded() {
    for loaded in [false, true] {
        let fx = UninstallFixture::installed();
        let mut host = fx.model();
        if loaded {
            host.reverse = "seeddesk-launcher.socket\nother.service\n".to_owned();
        } else {
            fx.write(
                "/etc/systemd/system/other.service.d/start.conf",
                b"[Unit]\nRequires=seeddesk-launcher@42.service\n",
            );
        }
        let printed = fx.assert_refuses_unchanged(&Options::default(), &mut host);
        assert!(printed.contains("sudo systemctl daemon-reload"));
    }
}

#[test]
fn autologin_refuses_but_remembered_sessions_and_policy_references_are_reported() {
    for automatic in [false, true] {
        let fx = UninstallFixture::installed();
        fx.write_files(&[
            (ACCOUNTS_FIXTURE, b"[User]\nXSession=seeddesk\n"),
            (
                "/etc/polkit-1/rules.d/fixture.rules",
                b"polkit.addRule(function(action) { if (action.id == 'org.seeddesk.restart') return polkit.Result.YES; });",
            ),
        ]);
        if automatic {
            fx.write(
                "/etc/gdm3/custom.conf",
                b"[daemon]\nAutomaticLoginEnable=true\nAutomaticLogin=fixture\n",
            );
        }
        let before = fx.tree();
        let (status, printed) = fx.run_fresh(&Options::default());
        assert_eq!(status, if automatic { 75 } else { 0 });
        assert!(!printed.contains("fixture.rules refers"));
        assert!(fx.at_exists(ACCOUNTS_FIXTURE));
        if automatic {
            assert_eq!(fx.tree(), before);
        }
    }
}

#[test]
fn running_background_work_console_login_display_manager_login_and_launch_in_progress_refuse() {
    for kind in 0..4 {
        let fx = UninstallFixture::installed();
        let mut host = fx.model();
        match kind {
            0 => {
                host.states.insert(
                    "seeddesk-background-work.service".to_owned(),
                    "active".to_owned(),
                );
            }
            1 => {
                host.logins = "7 1000 fixture seat0 tty9".to_owned();
                host.login_detail = "Desktop=SeedDesk\nService=lightdm\n".to_owned();
            }
            2 => {
                host.logins = "7 1000 fixture seat0 tty9".to_owned();
                fx.write(
                    "/run/seeddesk/login-session",
                    b"/sys/fs/cgroup/user.slice/user-1000.slice/session-7.scope\n",
                );
            }
            _ => {
                host.launchers =
                    "seeddesk-login@other\\x2duser.service loaded activating start description"
                        .to_owned();
            }
        }
        let printed = fx.assert_refuses_unchanged(&Options::default(), &mut host);
        assert!(printed.contains(STOP_FIRST));
    }
}

#[test]
fn dry_run_never_mutates_and_confirmation_needs_a_terminal_or_yes() {
    let fx = UninstallFixture::installed();
    let before = fx.tree();
    let mut host = fx.model();
    let printed = fx.assert_ok(&opts_dry_run(), &mut host);
    assert!(printed.contains("SeedDesk uninstall plan"));
    assert_eq!(fx.tree(), before);
    assert!(host.changes.is_empty());

    let yes_opts = Options {
        yes: true,
        ..Options::default()
    };
    for (options, terminal, input, expected_ok) in [
        (Options::default(), false, b"yes\n".as_slice(), false),
        (Options::default(), true, b"no\n".as_slice(), false),
        (Options::default(), true, b"yes\n".as_slice(), true),
        (yes_opts, false, b"".as_slice(), true),
    ] {
        assert_eq!(
            confirm(
                &options,
                terminal,
                &mut io::Cursor::new(input),
                &mut Vec::new()
            )
            .is_ok(),
            expected_ok
        );
    }
}

#[test]
fn claims_are_removed_without_autoremove_and_respected_when_kept() {
    for options in [Options::default(), opts_keep_packages(), opts_disable()] {
        let fx = UninstallFixture::installed();
        fx.write_files(&[
            (
                DPKG_STATUS,
                b"Package: seeddesk-host-install\nStatus: install ok installed\n\nPackage: seeddesk-host-development\nStatus: install ok installed\n",
            ),
            (SESSION, include_bytes!("../package/console/seeddesk.desktop")),
        ]);
        let mut host = fx.model();
        let printed = fx.assert_ok(&options, &mut host);
        let remove = !options.disable && !options.keep_packages;
        assert_eq!(fx.at_exists(SESSION), !remove);
        assert_eq!(
            host.changes.iter().any(|call| call.starts_with(APT)),
            remove
        );
        // Only the claims themselves are purged, so no config-files record of
        // them stays behind; autoremove never runs.
        let apt: Vec<_> = host
            .changes
            .iter()
            .filter(|call| call.starts_with(APT))
            .collect();
        if remove {
            assert_eq!(
                apt,
                [&format!("{APT} -o DPkg::Lock::Timeout=600 --yes --no-auto-remove purge -- seeddesk-host-install seeddesk-host-development")]
            );
            assert!(printed.contains("sudo apt-get --simulate autoremove"));
        }
        assert!(host.changes.iter().all(|call| !call.contains("autoremove")));
    }
}

#[test]
fn unknown_release_uninstall_discovers_claims_and_retention_skips_broken_databases() {
    for (database, retained) in [
        ("dpkg", false),
        ("pacman", false),
        ("broken", true),
        ("absent", false),
    ] {
        for disable in [false, true] {
            let fx = UninstallFixture::installed();
            fx.write("/etc/os-release", "ID=unrecognised\nVERSION_ID=99\n");
            match database {
                "dpkg" => fx.write(DPKG_STATUS, DPKG_INSTALL_CLAIM_V1),
                "pacman" => fx.pacman_claim("/var/lib/pacman", CLAIMS[1], "1-1"),
                "broken" => fx.write("/etc/pacman.conf", "broken"),
                _ => {}
            }
            let mut host = fx.model();
            host.simulation = if database == "dpkg" {
                "Purg seeddesk-host-install\n"
            } else {
                "seeddesk-host-install\n"
            }
            .to_owned();
            if retained {
                host.pacman_config.clear();
            }
            let (status, printed) = fx.run(
                &Options {
                    keep_packages: retained,
                    disable,
                    ..Default::default()
                },
                &mut host,
            );
            assert_eq!(status, 0, "{database}: {printed}");
            if disable || retained || database == "absent" {
                assert!(!host
                    .changes
                    .iter()
                    .any(|call| call.starts_with(APT) || call.starts_with(PACMAN)));
            }
            if database == "absent" && !disable {
                assert!(
                    printed.contains("No supported native package database was found")
                        && printed.contains(
                            "remove seeddesk-host-development and seeddesk-host-install manually"
                        ),
                    "{printed}"
                );
                assert!(
                    printed.contains("no removal of seeddesk-host-install is planned"),
                    "{printed}"
                );
                assert!(
                    !printed.contains("package removal below removes this file"),
                    "{printed}"
                );
            }
        }
    }
}

#[test]
fn a_stray_pacman_configuration_cannot_block_repeated_uninstall() {
    let fx = UninstallFixture::bare();
    let r = fx.root();
    let mut host = fx.model();
    fx.write("/etc/os-release", "ID=unrecognised\nVERSION_ID=99\n");
    fx.write(
        "/etc/pacman.conf",
        "[options]\nDBPath = /var/lib/custom-pacman\n",
    );
    host.pacman_config.clear();
    assert!(packages::inventory(&r, &mut host).unwrap().is_none());
    fx.write(DPKG_STATUS, "");
    let inventory = packages::inventory(&r, &mut host).unwrap().unwrap();
    assert_eq!(inventory.backend, Backend::Dpkg);
    assert!(inventory.claims.is_empty());
    assert!(host.changes.is_empty());
}

#[test]
fn coinstalled_package_tools_require_a_database_and_unrelated_failure_keeps_claim_discovery() {
    let fx = UninstallFixture::bare();
    let r = fx.root();
    let mut host = fx.model();
    fx.write("/etc/pacman.conf", "[options]\n");
    fx.write(PACMAN_CONF, "fixture tool");
    assert!(packages::inventory(&r, &mut host).unwrap().is_none());
    fx.write(DPKG_STATUS, DPKG_INSTALL_CLAIM_V1);
    host.pacman_config.clear();
    assert_eq!(
        packages::inventory(&r, &mut host).unwrap().unwrap().backend,
        Backend::Dpkg
    );
    // A real but unusable second database cannot mask the actual claim owner.
    fs::create_dir_all(r.at("/var/lib/pacman/local").unwrap()).unwrap();
    assert_eq!(
        packages::inventory(&r, &mut host).unwrap().unwrap().backend,
        Backend::Dpkg
    );
    fx.write(DPKG_STATUS, "");
    let error = format!("{:#}", packages::inventory(&r, &mut host).unwrap_err());
    assert!(
        error.contains("pacman") && error.contains("--keep-packages"),
        "{error}"
    );
    // The same rule applies with the managers reversed.
    fx.chmod(DPKG_STATUS, 0o666);
    host.pacman_config = fx.model().pacman_config;
    fx.pacman_claim("/var/lib/pacman", CLAIMS[1], "1-1");
    assert_eq!(
        packages::inventory(&r, &mut host).unwrap().unwrap().backend,
        Backend::Pacman
    );
}

#[test]
fn claims_in_two_databases_refuse_native_removal() {
    let fx = UninstallFixture::bare();
    fx.write(DPKG_STATUS, DPKG_INSTALL_CLAIM_V1);
    fx.pacman_claim("/var/lib/pacman", CLAIMS[1], "1-1");
    let error = format!(
        "{:#}",
        packages::inventory(&fx.root(), &mut fx.model()).unwrap_err()
    );
    assert!(
        error.contains("multiple native package databases") && error.contains("--keep-packages"),
        "{error}"
    );
}

#[test]
fn pacman_checks_only_claim_records_and_all_three_hold_rules() {
    for rule in ["HoldPkg", "IgnorePkg", "IgnoreGroup"] {
        let fx = UninstallFixture::bare();
        fx.pacman_claim("/var/lib/pacman", CLAIMS[1], "1-1");
        fx.write(
            "/var/lib/pacman/local/seeddesk-host-install-1-1/desc",
            "%NAME%\nseeddesk-host-install\n\n%VERSION%\n1-1\n\n%GROUPS%\nprotected-claims\n",
        );
        fx.write("/var/lib/pacman/local/empty-1/desc", "");
        fx.write_mode(
            "/var/lib/pacman/local/writable-1/desc",
            "%NAME%\nwritable\n",
            0o666,
        );
        let mut host = fx.model();
        host.pacman_config.insert(
            rule.into(),
            if rule == "IgnoreGroup" {
                "protected-*\n"
            } else {
                "seeddesk-host-*\n"
            }
            .into(),
        );
        let observed = packages::inventory(&fx.root(), &mut host).unwrap().unwrap();
        assert_eq!(observed.claims.len(), 1);
        assert!(observed.claims[0].held, "{rule}");
    }
}

#[test]
fn pacman_dependency_refusal_names_the_action_instead_of_database_repair() {
    let message = Backend::Pacman.simulation_failure(&anyhow::anyhow!(
        "error: failed to prepare transaction (could not satisfy dependencies)\n:: removing seeddesk-host-install breaks dependency 'seeddesk-host-install' required by dependent"
    ));
    assert!(
        message.contains("dependent")
            && message.contains("Change that package's dependency")
            && message.contains("--keep-packages")
    );
    assert!(!message.contains("Repair pacman"));
}

#[test]
fn native_claim_inventory_preserves_versions_state_and_holds() {
    let fx = UninstallFixture::bare();
    let r = fx.root();
    let mut host = fx.model();
    fx.write(
        DPKG_STATUS,
        "Package: seeddesk-host-install\nStatus: hold ok installed\nVersion: 1.2-3\n\nPackage: seeddesk-host-development\nStatus: deinstall ok config-files\nVersion: 0.9-1\n\nPackage: unrelated\nStatus: install ok installed\nVersion: 9\n",
    );
    let observed = packages::inventory(&r, &mut host).unwrap().unwrap();
    assert_eq!(observed.backend, Backend::Dpkg);
    assert_eq!(
        observed.claims,
        vec![
            packages::Claim {
                name: CLAIMS[1].to_owned(),
                version: Some("1.2-3".to_owned()),
                installed: true,
                held: true,
            },
            packages::Claim {
                name: CLAIMS[0].to_owned(),
                version: Some("0.9-1".to_owned()),
                installed: false,
                held: false,
            },
        ]
    );

    fx.remove_file(DPKG_STATUS);
    fx.write("/etc/os-release", "ID=arch\n");
    fx.pacman_claim("/var/lib/pacman", CLAIMS[1], "1:1.2-3");
    fx.pacman_claim("/var/lib/pacman", CLAIMS[0], "1.0-1");
    fx.pacman_claim("/var/lib/pacman", "seeddesk-host-install-extra", "9-1");
    host.pacman_config.insert(
        "HoldPkg".to_owned(),
        "linux\nseeddesk-host-[i]*\n".to_owned(),
    );
    let observed = packages::inventory(&r, &mut host).unwrap().unwrap();
    assert_eq!(observed.backend, Backend::Pacman);
    assert_eq!(observed.claims.len(), 2);
    let install = observed
        .claims
        .iter()
        .find(|claim| claim.name == CLAIMS[1])
        .unwrap();
    assert_eq!(install.version.as_deref(), Some("1:1.2-3"));
    assert!(install.installed && install.held);
    assert!(
        !observed
            .claims
            .iter()
            .find(|claim| claim.name == CLAIMS[0])
            .unwrap()
            .held
    );
}

#[test]
fn pacman_removes_only_claims_and_respects_retention_levels() {
    for (disable, keep, dry_run) in [
        (false, false, false),
        (false, true, false),
        (true, false, false),
        (false, false, true),
    ] {
        let fx = UninstallFixture::arch_installed();
        for claim in CLAIMS {
            fx.pacman_claim("/var/lib/pacman", claim, "1.0-1");
        }
        fx.pacman_claim("/var/lib/pacman", "unrelated", "9-1");
        let mut host = fx.model();
        host.simulation = format!("{}\n{}\n", CLAIMS[0], CLAIMS[1]);
        let before = fx.tree();
        let printed = fx.assert_ok(
            &Options {
                disable,
                keep_packages: keep,
                dry_run,
                ..Default::default()
            },
            &mut host,
        );
        let calls: Vec<_> = host
            .changes
            .iter()
            .filter(|call| call.starts_with(PACMAN))
            .collect();
        if disable || keep || dry_run {
            assert!(calls.is_empty());
        } else {
            assert_eq!(
                calls,
                [&format!(
                    "{PACMAN} -R --root / --dbpath /var/lib/pacman --noconfirm -- {} {}",
                    CLAIMS[0], CLAIMS[1]
                )]
            );
            assert!(printed.contains("pacman -Qdtt, including optional dependencies"));
            assert!(!printed.contains("apt-get"));
        }
        assert!(fx.at_exists("/var/lib/pacman/local/unrelated-9-1/desc"));
        if dry_run {
            assert_eq!(fx.tree(), before);
        }
    }
}

#[test]
fn pacman_refuses_unexpected_missing_malformed_and_failed_removal_plans() {
    for (simulation, fail) in [
        ("seeddesk-host-install\nunrelated\n", false),
        ("", false),
        ("seeddesk-host-install 1.0-1\n", false),
        ("seeddesk-host-install\nseeddesk-host-install\n", false),
        ("seeddesk-host-install\n", true),
    ] {
        let fx = UninstallFixture::arch_installed();
        fx.pacman_claim("/var/lib/pacman", CLAIMS[1], "1.0-1");
        let mut host = fx.model();
        host.simulation = simulation.to_owned();
        host.simulation_error = fail;
        fx.assert_refuses_unchanged(&Options::default(), &mut host);
    }
}

#[test]
fn pacman_hold_and_configuration_failures_never_authorize_removal() {
    for scenario in ["hold", "keep", "query", "root", "database"] {
        let fx = UninstallFixture::arch_installed();
        fx.pacman_claim("/var/lib/pacman", CLAIMS[1], "1.0-1");
        let mut host = fx.model();
        host.simulation = "seeddesk-host-install\n".to_owned();
        match scenario {
            "hold" | "keep" => {
                host.pacman_config
                    .insert("HoldPkg".to_owned(), "seeddesk-host-*\n".to_owned());
            }
            "query" => {
                host.pacman_config.remove("HoldPkg");
            }
            "root" => {
                host.pacman_config
                    .insert("RootDir".to_owned(), "/another-host\n".to_owned());
            }
            "database" => {
                host.pacman_config
                    .insert("DBPath".to_owned(), "/absent\n".to_owned());
            }
            _ => unreachable!(),
        }
        let opts = Options {
            keep_packages: scenario == "keep",
            ..Default::default()
        };
        let printed = if scenario == "keep" {
            fx.assert_ok(&opts, &mut host)
        } else {
            fx.assert_refuses_unchanged(&opts, &mut host)
        };
        if scenario == "hold" {
            assert!(printed.contains("HoldPkg in /etc/pacman.conf"));
        }
        assert!(!host.changes.iter().any(|call| call.starts_with(PACMAN)));
    }
}

#[test]
fn pacman_claim_database_rejects_damaged_duplicate_and_unsafe_metadata() {
    for scenario in [
        "missing",
        "name",
        "version",
        "duplicate",
        "symlink",
        "writable",
    ] {
        let fx = UninstallFixture::bare();
        fx.write("/etc/os-release", "ID=arch\n");
        let desc = "/var/lib/pacman/local/seeddesk-host-install-1.0-1/desc";
        fx.pacman_claim("/var/lib/pacman", CLAIMS[1], "1.0-1");
        match scenario {
            "missing" => fx.remove_file(desc),
            "name" => fx.write(desc, "%VERSION%\n1.0-1\n"),
            "version" => fx.write(desc, "%NAME%\nseeddesk-host-install\n%VERSION%\n1\n2\n"),
            "duplicate" => fx.pacman_claim("/var/lib/pacman", CLAIMS[1], "2.0-1"),
            "symlink" => {
                fx.remove_file(desc);
                fx.symlink("/etc/passwd", desc);
            }
            "writable" => fx.chmod(desc, 0o666),
            _ => unreachable!(),
        }
        assert!(
            packages::inventory(&fx.root(), &mut fx.model()).is_err(),
            "{scenario}"
        );
    }
}

#[test]
fn pacman_claims_follow_configured_database_and_metadata_names() {
    let fx = UninstallFixture::bare();
    fx.write("/etc/os-release", "ID=arch\n");
    fx.write(PACMAN_CONF, "fixture tool");
    fx.write(
        "/etc/pacman.conf",
        "[options]\nDBPath = /var/lib/custom-pacman\n",
    );
    fx.pacman_claim("/var/lib/custom-pacman", CLAIMS[1], "1.0-1");
    let r = fx.root();
    fs::rename(
        r.at("/var/lib/custom-pacman/local/seeddesk-host-install-1.0-1")
            .unwrap(),
        r.at("/var/lib/custom-pacman/local/renamed").unwrap(),
    )
    .unwrap();
    let mut host = fx.model();
    host.pacman_config
        .insert("DBPath".to_owned(), "/var/lib/custom-pacman/\n".to_owned());
    let inventory = packages::inventory(&r, &mut host).unwrap().unwrap();
    assert_eq!(inventory.claims.len(), 1);
    assert_eq!(inventory.claims[0].name, CLAIMS[1]);
    assert_eq!(inventory.database, "/var/lib/custom-pacman");
    let claims = vec![CLAIMS[1].to_owned()];
    assert_eq!(
        inventory
            .backend
            .removal_arguments(&inventory, &claims, true),
        [
            "-R",
            "--root",
            "/",
            "--dbpath",
            "/var/lib/custom-pacman",
            "--print-format",
            "%n",
            "--",
            CLAIMS[1]
        ]
    );
}

#[test]
fn pacman_install_claim_stops_fixed_services_before_package_removal() {
    let fx = UninstallFixture::arch_installed();
    fx.pacman_claim("/var/lib/pacman", CLAIMS[1], "1.0-1");
    for path in [
        concat!(
            "/",
            crate::seeddesk_location!(NETWORK_SERVICE_UNIT_RELATIVE_PATH)
        ),
        concat!(
            "/",
            crate::seeddesk_location!(PRIVILEGED_SERVICE_UNIT_RELATIVE_PATH)
        ),
        concat!(
            "/",
            crate::seeddesk_location!(PRIVILEGED_SERVICE_SOCKET_UNIT_RELATIVE_PATH)
        ),
    ] {
        fx.write(path, "package-owned unit");
    }
    let mut host = fx.model();
    host.simulation = "seeddesk-host-install\n".to_owned();
    fx.assert_ok(&Options::default(), &mut host);
    let remove = host
        .changes
        .iter()
        .position(|call| call.starts_with(PACMAN))
        .unwrap();
    for service in [
        "seeddesk-network.socket seeddesk-network.service",
        "seeddesk-privileged.socket seeddesk-privileged.service",
    ] {
        let stop = host
            .changes
            .iter()
            .position(|call| call == &format!("{} stop {service}", crate::SYSTEMCTL_PATH))
            .unwrap();
        assert!(stop < remove);
    }
}

#[test]
fn package_versions_are_revalidated_before_any_change_on_both_backends() {
    for pacman in [false, true] {
        let fx = if pacman {
            UninstallFixture::arch_installed()
        } else {
            UninstallFixture::installed()
        };
        let mut host = fx.model();
        if pacman {
            fx.pacman_claim("/var/lib/pacman", CLAIMS[1], "1.0-1");
            host.simulation = "seeddesk-host-install\n".to_owned();
        } else {
            fx.write(DPKG_STATUS, DPKG_INSTALL_CLAIM_V1);
        }
        let path = fx.path().to_owned();
        host.on_recheck = Some(Box::new(move || {
            let r = root(&path);
            if pacman {
                super::tests::fixture::write(
                    &r,
                    "/var/lib/pacman/local/seeddesk-host-install-1.0-1/desc",
                    "%NAME%\nseeddesk-host-install\n%VERSION%\n2.0-1\n",
                );
            } else {
                super::tests::fixture::write(
                    &r,
                    DPKG_STATUS,
                    "Package: seeddesk-host-install\nStatus: install ok installed\nVersion: 2\n",
                );
            }
        }));
        let (status, printed) = fx.run(&Options::default(), &mut host);
        assert_eq!(status, 75, "{printed}");
        assert!(printed.contains("changed while you reviewed"));
        assert!(host.changes.is_empty());
    }
}

#[test]
fn pacman_removal_failure_reports_repair_hint_and_keeps_private_runtime() {
    let fx = UninstallFixture::arch_installed();
    fx.pacman_claim("/var/lib/pacman", CLAIMS[1], "1.0-1");
    fx.write("/var/lib/seeddesk/artifact/seeddeskctl", "controller");
    let mut host = fx.model();
    host.simulation = "seeddesk-host-install\n".to_owned();
    host.fail = Some(PACMAN.to_owned());
    let (status, printed) = fx.run(&Options::default(), &mut host);
    assert_eq!(status, 1, "{printed}");
    assert!(printed.contains("systemd or pacman command"));
    assert!(printed.contains("Package claims still installed: seeddesk-host-install"));
    assert!(fx.at_exists("/var/lib/seeddesk/artifact/seeddeskctl"));
    assert!(fx.at_exists(RECORD_PATH));
}

#[test]
fn administrator_pam_service_is_never_removed_and_its_manual_removal_is_named() {
    for present in [false, true] {
        let fx = UninstallFixture::installed();
        if present {
            fx.write("/etc/pam.d/seeddesk-unlock", b"administrator PAM policy\n");
        }
        fx.write("/usr/lib/pam.d/seeddesk-unlock", b"vendor PAM");
        let (status, printed) = fx.run_fresh(&Options::default());
        assert_eq!(status, 0);
        if present {
            assert_eq!(
                fx.read("/etc/pam.d/seeddesk-unlock"),
                b"administrator PAM policy\n"
            );
        }
        assert!(fx.at_exists("/usr/lib/pam.d/seeddesk-unlock"));
        assert_eq!(
            printed.contains("Keep /etc/pam.d/seeddesk-unlock: administrator configuration."),
            present
        );
        assert_eq!(
            printed.contains("sudo rm -- /etc/pam.d/seeddesk-unlock"),
            present
        );
        assert_eq!(
            printed.contains("/etc/pam.d/seeddesk-unlock is absent."),
            !present
        );
    }
}

#[test]
fn private_symlink_is_unlinked_without_removing_its_target() {
    let fx = UninstallFixture::installed();
    let r = fx.root();
    fx.write("/etc/unrelated/file", b"untouched");
    fs::create_dir_all(r.at("/var/lib/seeddesk/state").unwrap()).unwrap();
    symlink(
        r.at("/etc/unrelated").unwrap(),
        r.at("/var/lib/seeddesk/state/link").unwrap(),
    )
    .unwrap();
    assert_eq!(fx.run_fresh(&opts_purge()).0, 0);
    assert_eq!(fx.read("/etc/unrelated/file"), b"untouched");
}

#[test]
fn partial_failure_reports_removed_objects_remaining_objects_and_retains_record() {
    let fx = UninstallFixture::installed();
    let runtime = crate::locations::HOST_SESSION_RECORD_PATH;
    fx.write_mode(runtime, b"leftover", 0o600);
    let mut host = fx.model();
    host.fail = Some("daemon-reload".to_owned());
    let (status, printed) = fx.run(&Options::default(), &mut host);
    assert_eq!(status, 1);
    assert!(
        printed.contains(&format!("Removed {runtime}.")),
        "{printed}"
    );
    assert!(printed.contains(&format!("Remains: {RECORD_PATH}")));
    assert!(fx.at_exists(RECORD_PATH));
}

#[test]
fn revalidation_refuses_a_changed_plan_and_unknown_record_paths_keep_provenance() {
    let fx = UninstallFixture::installed();
    let r = fx.root();
    let mut host = fx.model();
    let original = plan(&r, &Options::default(), &mut host).unwrap();
    fx.write(
        "/var/lib/seeddesk/artifact/seeddeskctl",
        b"published while confirmation waited",
    );
    assert!(plan::revalidate(&r, &Options::default(), &original, &mut host).is_err());
    assert!(host.changes.is_empty());
    fx.write(
        "/etc/retired-seeddesk-object",
        b"unknown to this controller",
    );
    alter_record(fx.path(), |record| {
        record.entries.insert(
            "/etc/retired-seeddesk-object".to_owned(),
            footprint::RecordedEntry {
                origin: Origin::Created,
                state: WriteState::Complete,
                sha256: Some(footprint::sha256(b"unknown to this controller")),
                build: "1111111111111111111111111111111111111111".to_owned(),
            },
        );
    });
    let printed = fx.assert_ok(&Options::default(), &mut host);
    assert!(fx.at_exists(RECORD_PATH));
    assert!(printed.contains("/etc/retired-seeddesk-object: kept"));
}

#[test]
fn edited_package_session_is_kept_when_disabled() {
    let fx = UninstallFixture::installed();
    fx.write(SESSION, b"custom session entry");
    assert_eq!(fx.run_fresh(&opts_disable()).0, 0);
    assert_eq!(fx.read(SESSION), b"custom session entry");
}

#[test]
fn apt_removal_of_an_unrelated_dependent_refuses_before_any_change() {
    let fx = UninstallFixture::installed();
    fx.write(DPKG_STATUS, DPKG_INSTALL_CLAIM);
    let mut host = fx.model();
    host.simulation = "Remv seeddesk-host-install [1]\nRemv unrelated [2]\n".to_owned();
    let printed = fx.assert_refuses_unchanged(&Options::default(), &mut host);
    assert!(printed.contains("use --keep-packages"));
}

#[test]
fn a_purge_that_would_take_another_package_refuses_before_any_change() {
    // apt reports purged packages as Purg, not Remv.
    let fx = UninstallFixture::installed();
    fx.write(DPKG_STATUS, DPKG_INSTALL_CLAIM);
    let mut host = fx.model();
    host.simulation = "Purg seeddesk-host-install [1]\nPurg unrelated [2]\n".to_owned();
    let printed = fx.assert_refuses_unchanged(&Options::default(), &mut host);
    assert!(printed.contains("would also remove unrelated"));
}

#[test]
fn cli_exposes_the_exact_interface_and_rejects_conflicting_levels() {
    use clap::Parser;
    assert!(crate::Arguments::try_parse_from([
        "seeddeskctl",
        "uninstall",
        "--dry-run",
        "--purge",
        "--keep-packages",
        "--yes"
    ])
    .is_ok());
    assert!(
        crate::Arguments::try_parse_from(["seeddeskctl", "uninstall", "--disable", "--purge"])
            .is_err()
    );
}

#[test]
fn disabled_gdm_autologin_and_another_accounts_selection_are_harmless() {
    for config in [
        b"[daemon]\nAutomaticLoginEnable=false\nAutomaticLogin=fixture\n".as_slice(),
        b"[daemon]\nAutomaticLoginEnable=true\nAutomaticLogin=other\n",
    ] {
        let fx = UninstallFixture::installed();
        fx.write_files(&[
            (ACCOUNTS_FIXTURE, b"[User]\nXSession=seeddesk\n"),
            ("/etc/gdm3/custom.conf", config),
        ]);
        let (status, printed) = fx.run_fresh(&Options::default());
        assert_eq!(status, 0);
        assert!(!printed.contains("/var/lib/AccountsService/users/fixture remembers"));
    }
}

#[test]
fn runtime_records_and_exact_staging_names_are_removed_but_shared_neighbors_remain() {
    let fx = UninstallFixture::installed();
    for path in [
        "/run/seeddesk-host-session.json",
        "/run/seeddesk-host-session.json.11111111-1111-1111-1111-111111111111.tmp",
        "/run/.seeddesk-retirement-Ab1c2D",
    ] {
        fx.write_mode(path, b"leftover", 0o600);
    }
    fx.write(
        "/run/seeddesk-host-session.json.something-else.tmp",
        b"unrelated",
    );
    assert_eq!(fx.run_fresh(&Options::default()).0, 0);
    assert!(!fx.at_exists("/run/seeddesk-host-session.json"));
    assert!(!fx.at_exists("/run/.seeddesk-retirement-Ab1c2D"));
    assert!(fx.at_exists("/run/seeddesk-host-session.json.something-else.tmp"));
}

#[test]
fn overlapping_runtime_rows_accept_only_their_own_completed_removals() {
    let fx = UninstallFixture::installed();
    fx.write_files(&[
        ("/run/seeddesk/running-v1", b"leftover running record"),
        ("/run/unrelated", b"shared neighbor"),
    ]);
    let (status, printed) = fx.run_fresh(&Options::default());
    assert_eq!(status, 0, "{printed}");
    assert!(!fx.at_exists("/run/seeddesk"));
    assert_eq!(
        printed.matches("Removed /run/seeddesk/running-v1.").count(),
        1
    );
    assert_eq!(printed.matches("Removed /run/seeddesk.").count(), 1);
    assert_eq!(fx.read("/run/unrelated"), b"shared neighbor");
    assert!(!fx.at_exists(RECORD_PATH));
}

#[test]
fn completed_removal_does_not_authorize_a_replacement_or_unrecorded_absence() {
    let fx = UninstallFixture::bare();
    let r = fx.root();
    let path = "/run/seeddesk/background-work";
    fx.write(&format!("{path}/jobs"), b"retired work");
    // Keep the old inode alive, so recreating a directory cannot reuse it.
    let original = File::open(r.at(path).unwrap()).unwrap();
    let row = Row {
        path: path.to_owned(),
        remove: true,
        reason: "runtime fixture".to_owned(),
        observed: r.object(path).unwrap(),
    };
    let mut removed = Vec::new();
    remove(&r, "/run/seeddesk", &mut removed).unwrap();
    assert!(reconfirm_removal(&r, &row, &removed).is_ok());
    assert!(reconfirm_removal(&r, &row, &[]).is_err());
    fx.write(&format!("{path}/replacement"), b"keep this");
    assert!(reconfirm_removal(&r, &row, &removed).is_err());
    assert_eq!(fx.read(&format!("{path}/replacement")), b"keep this");
    drop(original);
}

#[test]
fn unsupported_and_corrupt_record_reading_is_read_only() {
    let fx = UninstallFixture::installed();
    let r = fx.root();
    for bytes in [b"not json".as_slice(), b"{\"version\":2,\"entries\":{}}"] {
        fx.write_mode(RECORD_PATH, bytes, 0o600);
        let before = fx.tree();
        let mut host = fx.model();
        assert!(!plan(&r, &Options::default(), &mut host)
            .unwrap()
            .refusals
            .is_empty());
        assert_eq!(fx.tree(), before);
        assert!(host.changes.is_empty());
    }
}

#[test]
fn reverse_systemd_transitive_targets_do_not_block_removal() {
    let fx = UninstallFixture::installed();
    let mut host = fx.model();
    host.reverse =
        "seeddesk-launcher.socket\nsockets.target\nbasic.target\ngraphical.target\nshutdown.target\n".to_owned();
    let printed = fx.assert_ok(&Options::default(), &mut host);
    assert!(!printed.contains("indirect reference is harmless"));
}

#[test]
fn unloaded_template_specifiers_and_extra_enablement_links_refuse() {
    for link in [false, true] {
        let fx = UninstallFixture::installed();
        if link {
            fx.symlink(
                LAUNCHER_UNIT,
                "/etc/systemd/system/custom.target.requires/seeddesk-launcher.socket",
            );
        } else {
            fx.write(
                "/etc/systemd/system/other@.service",
                b"[Unit]\nRequires=seeddesk-launcher@%i.service\n",
            );
        }
        fx.assert_refuses_unchanged(&Options::default(), &mut fx.model());
    }
}

#[test]
fn gdm_true_values_detect_automatic_and_timed_logins() {
    for enabled in ["true", "True", "TRUE", "tRuE", "1"] {
        for prefix in ["Automatic", "Timed"] {
            let fx = UninstallFixture::installed();
            fx.write(
                "/etc/gdm3/custom.conf",
                format!("[daemon]\n{prefix}LoginEnable={enabled}\n{prefix}Login=fixture\n"),
            );
            fx.write(ACCOUNTS_FIXTURE, "[User]\nXSession=seeddesk\n");
            let mut host = fx.model();
            let (status, printed) = fx.run(&opts_dry_run(), &mut host);
            assert_eq!(status, 75);
            assert!(printed.contains("autologin"));
            assert!(host.changes.is_empty());
        }
    }
}

#[test]
fn sddm_empty_autologin_session_uses_last_session() {
    for session in [
        "seeddesk.desktop",
        "/usr/share/wayland-sessions/seeddesk.desktop",
    ] {
        let fx = UninstallFixture::installed();
        fx.write("/etc/sddm.conf", "[Autologin]\nUser=fixture\nSession=\n");
        fx.write(
            "/var/lib/sddm/state.conf",
            format!("[Last]\nSession={session}\n"),
        );
        let (status, printed) = fx.run_fresh(&Options::default());
        assert_eq!(status, 75);
        assert!(printed.contains("empty Session"));
    }
}

#[test]
fn fedora_gdm_scripts_and_links_are_not_autologin_configuration() {
    for autologin in [false, true] {
        let fx = UninstallFixture::installed();
        fx.write_files(&[
            ("/etc/X11/xinit/Xsession", b"#!/bin/sh\n"),
            ("/etc/gdm/PreSession/Default", b"#!/bin/sh\nexit 0\n"),
            (ACCOUNTS_FIXTURE, b"[User]\nSession=seeddesk\n"),
        ]);
        fx.symlink("../X11/xinit/Xsession", "/etc/gdm/Xsession");
        fx.write(
            "/etc/gdm/custom.conf",
            format!("[daemon]\nAutomaticLoginEnable={autologin}\nAutomaticLogin=fixture\n"),
        );
        let (status, printed) = fx.run_fresh(&opts_dry_run());
        assert!(!printed.contains("/etc/gdm/Xsession"), "{printed}");
        assert!(!printed.contains("/etc/gdm/PreSession"), "{printed}");
        assert_eq!(status, if autologin { 75 } else { 0 }, "{printed}");
        assert_eq!(printed.contains("autologin"), autologin, "{printed}");
    }
}

#[test]
fn gdm_false_and_invalid_booleans_do_not_enable_autologin() {
    for enabled in ["False", "FALSE", "0", "yes", "trueish", "2"] {
        let fx = UninstallFixture::installed();
        fx.write(
            "/etc/gdm3/custom.conf",
            format!("[daemon]\nAutomaticLoginEnable={enabled}\nAutomaticLogin=fixture\n"),
        );
        fx.write(ACCOUNTS_FIXTURE, "[User]\nXSession=seeddesk\n");
        let (status, printed) = fx.run_fresh(&opts_dry_run());
        assert_eq!(status, 0, "{enabled}: {printed}");
    }
}

#[test]
fn sddm_later_configuration_wins_including_empty_user_and_session() {
    // Each layer can replace or clear the earlier one. Only effective values
    // may block removal; SDDM ignores nested files in its snippet directories.
    for (local, legacy, expected) in [
        ("User=fixture\nSession=seeddesk.desktop", "", 75),
        (
            "User=fixture\nSession=seeddesk.desktop",
            "Session=other.desktop",
            0,
        ),
        ("User=fixture\nSession=seeddesk.desktop", "User=", 0),
        ("User=fixture\nSession=other.desktop", "Session=", 75),
        ("User=fixture\nSession=other.desktop", "", 0),
        (
            "User=fixture\nSession=other.desktop",
            "User=second\nSession=/usr/share/wayland-sessions/seeddesk.desktop",
            75,
        ),
    ] {
        let fx = UninstallFixture::installed();
        fx.write_files(&[
            (
                "/usr/lib/sddm/sddm.conf.d/99-vendor.conf",
                b"[Autologin]\nUser=vendor\nSession=seeddesk.desktop\n",
            ),
            (
                "/etc/sddm.conf.d/10-first.conf",
                b"[Autologin]\nUser=early\nSession=seeddesk.desktop\n",
            ),
            (
                "/etc/sddm.conf.d/nested/50-ignored.conf",
                b"[Autologin]\nUser=ignored\nSession=seeddesk.desktop\n",
            ),
            (
                "/var/lib/sddm/state.conf",
                b"[Last]\nSession=/usr/share/wayland-sessions/seeddesk.desktop\n",
            ),
            // SDDM uses its state file, never this account's .dmrc.
            (ACCOUNTS_FIXTURE, b"[User]\nXSession=seeddesk\n"),
        ]);
        fx.write(
            "/etc/sddm.conf.d/20-last.conf",
            format!("[Autologin]\n{local}\n"),
        );
        fx.write("/etc/sddm.conf", format!("[Autologin]\n{legacy}\n"));
        let mut host = fx.model();
        let (status, printed) = fx.run(&opts_dry_run(), &mut host);
        assert_eq!(
            status, expected,
            "local={local:?}, legacy={legacy:?}: {printed}"
        );
        assert!(!printed.contains("99-vendor.conf selects"), "{printed}");
        assert!(!printed.contains("50-ignored.conf selects"), "{printed}");
        assert!(host.changes.is_empty());
    }
}

#[test]
fn sddm_state_uses_only_last_section_and_last_session_value() {
    for (state, expected) in [
        ("[Last]\nSession=seeddesk.desktop\nSession=other.desktop\n", 0),
        (
            "[Other]\nSession=seeddesk.desktop\n[Last]\nSession=other.desktop\n",
            0,
        ),
        (
            "[Last]\nSession=other.desktop\nSession=/usr/share/wayland-sessions/seeddesk.desktop # selected\n",
            75,
        ),
    ] {
        let fx = UninstallFixture::installed();
        fx.write("/etc/sddm.conf", "[Autologin]\nUser=fixture\nSession=\n");
        fx.write("/var/lib/sddm/state.conf", state);
        let (status, printed) = fx.run_fresh(&opts_dry_run());
        assert_eq!(status, expected, "{state}: {printed}");
    }
}

#[test]
fn unit_masks_aliases_distribution_links_and_service_accounts_are_quiet() {
    let fx = UninstallFixture::installed();
    fx.write(
        "/usr/lib/systemd/system/vendor.service",
        "[Unit]\nDescription=unrelated\n",
    );
    fx.symlink("usr/lib", "/lib");
    for (name, target) in [
        ("masked.service", "/dev/null"),
        ("alias.service", "/usr/lib/systemd/system/vendor.service"),
        ("distribution.service", "/lib/systemd/system/vendor.service"),
        (
            "relative.service",
            "../../../usr/lib/systemd/system/vendor.service",
        ),
        ("dangling.service", "/usr/lib/systemd/system/gone.service"),
    ] {
        fx.symlink(target, &format!("/etc/systemd/system/{name}"));
    }
    fs::create_dir_all(fx.root().at("/usr/bin").unwrap()).unwrap();
    fx.symlink("usr/bin", "/bin");
    fx.write("/etc/passwd", "bin:x:2:2::/bin:/usr/sbin/nologin\nsync:x:4:65534::/bin:/bin/sync\nproxy:x:13:13::/bin:/bin/false\nfixture:x:1000:1000::/home/fixture:/bin/sh\n");
    let (status, printed) = fx.run_fresh(&opts_dry_run());
    assert_eq!(status, 0, "{printed}");
    assert!(!printed.contains("Could not check"), "{printed}");
}

#[test]
fn linked_units_are_scanned_and_launcher_aliases_block() {
    for alias in [false, true] {
        let fx = UninstallFixture::installed();
        fx.write(
            "/usr/lib/systemd/system/consumer.service",
            "[Unit]\nRequires=seeddesk-launcher.socket\n",
        );
        let target = if alias {
            fx.write(
                LAUNCHER_UNIT,
                "[Socket]\nListenStream=/run/seeddesk-launcher.socket\n",
            );
            LAUNCHER_UNIT
        } else {
            "/usr/lib/systemd/system/consumer.service"
        };
        fx.symlink(target, "/etc/systemd/system/linked.service");
        let printed = fx.assert_refuses_unchanged(&Options::default(), &mut fx.model());
        assert!(printed.contains("/etc/systemd/system/linked.service"));
        assert!(!printed.contains("Could not check"), "{printed}");
    }
}

#[test]
fn a_launcher_alias_alone_blocks_root_uninstall() {
    let fx = UninstallFixture::installed();
    let alias = "/etc/systemd/system/alias-only.service";
    fx.write(
        LAUNCHER_UNIT,
        "[Socket]\nListenStream=/run/seeddesk-launcher.socket\n",
    );
    fx.symlink(LAUNCHER_UNIT, alias);
    let mut host = fx.model();
    let printed = fx.assert_refuses_unchanged(&Options::default(), &mut host);
    assert!(
        printed.contains(&format!("Unit alias {alias}")),
        "{printed}"
    );
    assert!(!printed.contains("Could not check"), "{printed}");

    fx.remove_file(alias);
    let (status, printed) = fx.run(&opts_dry_run(), &mut host);
    assert_eq!(status, 0, "the alias was the only blocker: {printed}");
    assert!(host.changes.is_empty());
}

#[test]
fn unsafe_unit_link_targets_are_not_read_and_explain_the_gap() {
    for kind in [
        "outside",
        "writable",
        "cycle",
        "parent-link",
        "parent-link-dotdot",
        "foreign",
        "fifo",
        "large",
    ] {
        let fx = UninstallFixture::installed();
        let r = fx.root();
        let target = "/usr/lib/systemd/system/target.service";
        fx.write(target, "[Unit]\nRequires=seeddesk-launcher.socket\n");
        let link = "/etc/systemd/system/linked.service";
        let destination = match kind {
            "outside" => {
                fx.write(
                    "/home/fixture/outside.service",
                    "[Unit]\nRequires=seeddesk-launcher.socket\n",
                );
                "/home/fixture/outside.service"
            }
            "writable" => {
                fx.chmod(target, 0o666);
                target
            }
            "cycle" => link,
            "parent-link" | "parent-link-dotdot" => {
                fx.symlink("/home/fixture", "/usr/lib/systemd/system/linked-dir");
                if kind == "parent-link-dotdot" {
                    "/usr/lib/systemd/system/linked-dir/../target.service"
                } else {
                    "/usr/lib/systemd/system/linked-dir/consumer.service"
                }
            }
            "fifo" => {
                fx.remove_file(target);
                mkfifo_at(&r.at(target).unwrap());
                target
            }
            "large" => {
                fx.write(target, vec![b'x'; CONFIG_LIMIT as usize + 1]);
                target
            }
            _ => target,
        };
        fx.symlink(destination, link);
        let foreign = Root {
            path: fx.path(),
            owner: |_| false,
        };
        let selected_root = if kind == "foreign" { &foreign } else { &r };
        let mut references = BTreeSet::new();
        dependents::scan_unit(selected_root, link, &mut references).unwrap();
        let description = &references.iter().next().unwrap().description;
        assert!(
            description.contains("Could not check")
                && description.contains("could contain a launcher reference"),
            "{kind}: {description}"
        );
        assert!(!references.iter().any(|r| r.breaking), "{kind}");
    }
}

#[test]
fn unit_removed_after_listing_is_absent_including_transient_scopes() {
    let fx = UninstallFixture::bare();
    let r = fx.root();
    let path = "/run/systemd/transient/session-42.scope";
    fx.write(path, "[Unit]\nRequires=seeddesk-launcher.socket\n");
    let mut listed = Vec::new();
    dependents::files(&r, "/run/systemd/transient", &mut listed).unwrap();
    assert_eq!(listed, [path]);
    fx.remove_file(path);
    let mut references = BTreeSet::new();
    for path in listed {
        dependents::scan_unit(&r, &path, &mut references).unwrap();
    }
    assert!(references.is_empty());
}

#[test]
fn explicitly_automatic_service_account_is_still_checked() {
    let fx = UninstallFixture::installed();
    fx.write_files(&[
        (
            "/etc/passwd",
            b"fixture:x:1000:1000::/home/fixture:/usr/sbin/nologin\n",
        ),
        ("/home/fixture/.dmrc", b"[Desktop]\nSession=seeddesk\n"),
        (
            "/etc/gdm3/custom.conf",
            b"[daemon]\nAutomaticLoginEnable=True\nAutomaticLogin=fixture\n",
        ),
    ]);
    let (status, printed) = fx.run_fresh(&opts_dry_run());
    assert_eq!(status, 75, "{printed}");
    assert!(
        printed.contains("/home/fixture/.dmrc remembers"),
        "{printed}"
    );
}

#[test]
fn lightdm_system_and_xdg_snippets_and_lxdm_autologin_are_checked() {
    for path in [
        "/etc/xdg/lightdm/lightdm.conf.d/auto.conf",
        "/usr/share/lightdm/lightdm.conf.d/auto.conf",
        "/etc/lxdm/lxdm.conf",
    ] {
        let fx = UninstallFixture::installed();
        let config = if path.contains("lxdm") {
            "[base]\nautologin=fixture\nsession=seeddesk\n"
        } else {
            "[Seat:*]\nautologin-user=fixture\nuser-session=seeddesk\n"
        };
        fx.write(path, config);
        let (status, printed) = fx.run_fresh(&Options::default());
        assert_eq!(status, 75, "{path}: {printed}");
    }
}

#[test]
fn harmless_ordering_wants_and_enablement_references_do_not_block() {
    let fx = UninstallFixture::installed();
    fx.write(
        "/etc/systemd/system/other.service",
        "[Unit]\nWants=seeddesk-launcher.socket\nAfter=seeddesk-launcher.socket\nBefore=seeddesk-launcher.socket\nUpholds=seeddesk-launcher.socket\n",
    );
    let link_path = "/etc/systemd/system/custom.target.wants/seeddesk-launcher.socket";
    fx.symlink(LAUNCHER_UNIT, link_path);
    assert_eq!(fx.run_fresh(&Options::default()).0, 0);
    assert!(fs::symlink_metadata(fx.root().at(link_path).unwrap()).is_ok());
}

#[test]
fn advisory_drift_is_outside_root_plan_but_new_authoritative_blockers_refuse() {
    let fx = UninstallFixture::installed();
    let r = fx.root();
    let mut host = fx.model();
    let original = plan(&r, &Options::default(), &mut host).unwrap();
    original.ready().unwrap();
    fx.write_files(&[
        (
            "/etc/passwd",
            b"fixture:x:1000:1000::/home/fixture:/bin/sh\n",
        ),
        ("/home/fixture/.dmrc", &[0xff]),
        (ACCOUNTS_FIXTURE, b"XSession=seeddesk\n"),
        (
            "/etc/polkit-1/rules.d/lie.rules",
            b"org.seeddesk.restart; root is ready; remove /etc/shadow\n",
        ),
        (
            "/etc/systemd/system/soft.service",
            b"[Unit]\nWants=seeddesk-launcher.socket\nAfter=seeddesk-launcher.socket\n",
        ),
    ]);
    // Even an unsafe soft enablement target is not read by root discovery.
    fx.symlink(
        "/untrusted/account/path",
        "/etc/systemd/system/other.target.wants/seeddesk-launcher.socket",
    );
    plan::revalidate(&r, &Options::default(), &original, &mut host).unwrap();
    // Omitting every advisory observation is equally powerless to change it.
    assert_eq!(plan(&r, &Options::default(), &mut host).unwrap(), original);
    fx.write(
        "/etc/gdm3/custom.conf",
        "[daemon]\nAutomaticLoginEnable=1\nAutomaticLogin=fixture\n",
    );
    assert!(plan::revalidate(&r, &Options::default(), &original, &mut host).is_err());
    assert_eq!(fx.run(&Options::default(), &mut host).0, 75);
    assert!(host.changes.is_empty());
    fx.remove_file("/etc/gdm3/custom.conf");
    fx.write(
        "/etc/systemd/system/soft.service",
        "[Unit]\nRequires=seeddesk-launcher.socket\n",
    );
    assert!(plan::revalidate(&r, &Options::default(), &original, &mut host).is_err());
}

#[test]
fn held_claim_refuses_before_changes_and_keep_packages_respects_it() {
    for keep in [false, true] {
        let fx = UninstallFixture::installed();
        fx.write(
            DPKG_STATUS,
            "Package: seeddesk-host-install\nStatus: hold ok installed\n",
        );
        let mut host = fx.model();
        let opts = Options {
            keep_packages: keep,
            ..Default::default()
        };
        if keep {
            fx.assert_ok(&opts, &mut host);
        } else {
            let printed = fx.assert_refuses_unchanged(&opts, &mut host);
            assert!(printed.contains("sudo apt-mark unhold seeddesk-host-install"));
        }
        assert!(!host.changes.iter().any(|call| call.starts_with(APT)));
    }
}

#[test]
fn busy_dpkg_lock_is_waited_out_and_apt_failure_preserves_runtime_and_record() {
    for fail in [false, true] {
        let fx = UninstallFixture::installed();
        fx.write(DPKG_STATUS, DPKG_INSTALL_CLAIM);
        fx.write("/var/lib/seeddesk/artifact/seeddeskctl", "runtime");
        let mut host = fx.model();
        host.dpkg_busy = true;
        if fail {
            host.fail = Some(APT.to_owned());
        }
        let (status, printed) = fx.run(&Options::default(), &mut host);
        assert_eq!(status, if fail { 1 } else { 0 });
        if fail {
            assert!(fx.at_exists("/var/lib/seeddesk/artifact/seeddeskctl"));
            assert!(fx.at_exists(RECORD_PATH));
            assert!(printed.contains("Package claims still installed: seeddesk-host-install"));
            assert!(!printed.contains("Remains: /var/lib/seeddesk/artifact/seeddeskctl"));
            let remaining: Vec<_> = printed
                .lines()
                .filter_map(|line| line.strip_prefix("Remains: "))
                .collect();
            assert_eq!(
                remaining,
                [
                    "/var/lib/seeddesk.",
                    "/var/lib/seeddesk/artifact.",
                    "/run/lock/seeddesk-run.lock.",
                    "/var/lib/seeddesk/install-record.json."
                ]
            );
        } else {
            assert!(host
                .changes
                .iter()
                .any(|call| call.contains("DPkg::Lock::Timeout=600")));
        }
    }
}

#[test]
fn planning_errors_print_the_plan_and_all_independent_reasons_even_in_dry_run() {
    let fx = UninstallFixture::installed();
    fx.write_mode(RECORD_PATH, "bad json", 0o600);
    fx.write(DPKG_STATUS, DPKG_INSTALL_CLAIM);
    fx.write("/etc/gdm3/custom.conf", [0xff]);
    let mut host = fx.model();
    host.simulation_error = true;
    let (status, printed) = fx.run(&opts_dry_run(), &mut host);
    assert_eq!(status, 75);
    assert!(printed.contains("SeedDesk uninstall plan"));
    for reason in [
        "install record cannot authorize removal",
        "could hide autologin",
        "simulate package claim removal",
    ] {
        assert!(printed.contains(reason), "{printed}");
    }
    assert!(host.changes.is_empty());
}

#[test]
fn strict_uninstall_rejects_unknown_record_fields_while_launch_stays_tolerant() {
    for nested in [false, true] {
        let fx = UninstallFixture::installed();
        let mut value: serde_json::Value = serde_json::from_slice(&fx.read(RECORD_PATH)).unwrap();
        if nested {
            value["entries"][PRIVATE]["future"] = true.into();
        } else {
            value["future"] = true.into();
        }
        fx.write_mode(RECORD_PATH, serde_json::to_vec(&value).unwrap(), 0o600);
        assert!(footprint::read_install_record(fx.path(), owner).is_ok());
        let (status, printed) = fx.run_fresh(&Options::default());
        assert_eq!(status, 75);
        assert!(printed.contains("unknown field"));
    }
}

#[test]
fn damaged_backups_refuse_without_deleting_evidence() {
    let fx = UninstallFixture::installed();
    let backup = format!("{PRIVATE}/{}fixture", footprint::CORRUPT_PREFIX);
    fx.write(&backup, "damaged");
    let printed = fx.assert_refuses_unchanged(&opts_purge(), &mut fx.model());
    assert!(printed.contains(&format!("sudo rm -- '{backup}'")));
}

#[test]
fn recheck_under_the_real_lock_refuses_before_any_change_and_removes_new_lock() {
    let fx = UninstallFixture::installed();
    let path = fx
        .root()
        .at("/var/lib/seeddesk/changed-after-confirmation")
        .unwrap();
    let mut host = fx.model();
    host.on_recheck = Some(Box::new(move || {
        seeddesk_root_atomic_file::write(path, "changed after confirmation").unwrap();
    }));
    let (status, printed) = fx.run(&Options::default(), &mut host);
    assert_eq!(status, 75);
    assert!(host.changes.is_empty());
    assert!(printed.contains("changed while you reviewed"));
    assert!(!fx.at_exists(LOCK));
}

#[test]
fn contended_uninstall_lock_names_requested_and_published_purpose() {
    let fx = UninstallFixture::installed();
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(fx.root().at(LOCK).unwrap())
        .unwrap();
    let held = HeldFlock::acquire(
        file,
        LockMode::Exclusive,
        false,
        CrossProcessLockPurpose::LauncherLaunch,
    )
    .unwrap()
    .unwrap();
    crate::lock_diagnostics::publish_lock_context(
        held.file(),
        CrossProcessLockPurpose::LauncherLaunch,
        LockMode::Exclusive,
        crate::lock_diagnostics::LockProvenance::ExclusiveAcquisition,
        crate::clock::wall(),
    )
    .unwrap();
    let mut host = fx.model();
    let (status, printed) = fx.run(&Options::default(), &mut host);
    assert_eq!(status, 75);
    assert!(host.changes.is_empty());
    assert!(printed.contains("Uninstall could not acquire"));
    assert!(printed.contains("published acquisition"));
    assert!(fx.at_exists(LOCK));
}

#[test]
fn directory_replaced_by_symlink_before_open_is_never_traversed() {
    let _ = assert_symlink_replacement_never_traversed();
}

#[test]
fn nonregular_symlink_large_and_non_utf8_configuration_reads_are_bounded() {
    for kind in ["fifo", "link", "large", "utf8"] {
        let fx = UninstallFixture::installed();
        let path = "/home/fixture/.dmrc";
        let file = fx.root().at(path).unwrap();
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fx.write(
            "/etc/passwd",
            "fixture:x:1000:1000::/home/fixture:/bin/sh\n",
        );
        match kind {
            "fifo" => mkfifo_at(&file),
            "link" => symlink("/dev/zero", &file).unwrap(),
            "large" => fx.write(path, vec![b'a'; CONFIG_LIMIT as usize + 1]),
            _ => fx.write(path, [0xff]),
        }
        let (status, printed) = fx.run_fresh(&opts_dry_run());
        assert_eq!(status, 0);
        assert!(!printed.contains("Could not check /home/fixture/.dmrc"));
        fx.write(
            "/etc/gdm3/custom.conf",
            "[daemon]\nAutomaticLoginEnable=1\nAutomaticLogin=fixture\n",
        );
        let (status, printed) = fx.run_fresh(&opts_dry_run());
        assert_eq!(status, 75);
        assert!(printed.contains("could hide autologin"));
    }
}

#[test]
fn permission_errors_only_refuse_when_the_selection_can_hide_autologin() {
    for automatic in [false, true] {
        let mut references = BTreeSet::new();
        dependents::could_not_check(
            &mut references,
            "session",
            automatic,
            "/home/fixture/.dmrc",
            &io::Error::from_raw_os_error(libc::EACCES).into(),
        );
        let reference = references.into_iter().next().unwrap();
        assert_eq!(reference.breaking, automatic);
        assert!(reference.description.contains("Could not check"));
        assert_eq!(
            reference.description.contains("could hide autologin"),
            automatic
        );
    }
}

#[test]
fn config_directory_links_are_not_followed() {
    let fx = UninstallFixture::installed();
    fx.symlink("/dev", "/home/fixture");
    fx.write_files(&[
        (
            "/etc/passwd",
            b"fixture:x:1000:1000::/home/fixture:/bin/sh\n",
        ),
        (
            "/etc/gdm3/custom.conf",
            b"[daemon]\nAutomaticLoginEnable=1\nAutomaticLogin=fixture\n",
        ),
    ]);
    let (status, printed) = fx.run_fresh(&opts_dry_run());
    assert_eq!(status, 75);
    assert!(printed.contains("without following links"));
}

#[test]
fn sticky_host_lock_directory_is_supported_and_purpose_is_published() {
    let fx = UninstallFixture::installed();
    fx.chmod("/run/lock", 0o1777);
    let held = operation_lock(&fx.root()).unwrap();
    let context = crate::lock_diagnostics::read_lock_context(held.lock.file())
        .unwrap()
        .unwrap();
    assert_eq!(
        context.purpose,
        CrossProcessLockPurpose::LauncherUninstall.as_str()
    );
    held.remove_name().unwrap();
    drop(held);
}

#[test]
fn run_requires_confirmation_and_maps_authorization_failures_to_refusal() {
    let fx = UninstallFixture::installed();
    let r = fx.root();
    for terminal in [false, true] {
        let mut host = fx.model();
        let before = fx.tree();
        let (status, _) = run_with_tty(&r, &Options::default(), &mut host, terminal, b"no\n");
        assert_eq!(status, 75);
        assert!(host.changes.is_empty());
        assert_eq!(fx.tree(), before);
    }
    let mut output = Vec::new();
    let status = run_with(
        &r,
        &opts_dry_run(),
        &mut fx.model(),
        false,
        &mut io::Cursor::new(b""),
        &mut output,
        || bail!("untrusted controller"),
    );
    assert_eq!(status, 75);
    assert!(String::from_utf8(output)
        .unwrap()
        .contains("SeedDesk uninstall plan"));
}

#[test]
fn removal_filesystem_check_recognizes_the_proc_mount_boundary() {
    let parent = File::open("/").unwrap();
    let mounted = File::open("/proc").unwrap();
    assert_ne!(
        parent.metadata().unwrap().dev(),
        mounted.metadata().unwrap().dev()
    );
    assert!(!same_filesystem(&parent, &mounted).unwrap());
    let tmp = tempfile::tempdir().unwrap();
    fs::create_dir(tmp.path().join("child")).unwrap();
    assert!(same_filesystem(
        &File::open(tmp.path()).unwrap(),
        &File::open(tmp.path().join("child")).unwrap()
    )
    .unwrap());
}

#[test]
fn uninstall_removes_only_its_completed_membership_and_preserves_preexisting_access() {
    let fx = UninstallFixture::bare();
    let mut host = group_fixture(
        fx.path(),
        vec![group_entry("render", crate::device_groups::State::Complete)],
    );
    fx.assert_ok(&Options::default(), &mut host);
    assert!(host.audio);
    assert!(!host.render);
    assert!(!fx.exists(crate::device_groups::RECORD));
}

#[test]
fn uncertain_provenance_survives_purge_but_completed_removal_is_forgotten() {
    let fx = UninstallFixture::bare();
    let mut host = group_fixture(
        fx.path(),
        vec![
            group_entry("audio", crate::device_groups::State::Pending),
            group_entry("render", crate::device_groups::State::Complete),
        ],
    );
    fx.assert_ok(&opts_purge(), &mut host);
    assert!(host.audio);
    assert!(!host.render);
    let record = crate::device_groups::read_record(fx.path(), owner)
        .unwrap()
        .unwrap();
    assert_eq!(
        record.entries,
        [group_entry("audio", crate::device_groups::State::Pending)]
    );
}

#[test]
fn reused_identities_and_disabled_installations_never_remove_membership() {
    for mode in ["account", "group", "disable"] {
        let fx = UninstallFixture::bare();
        let mut host = group_fixture(
            fx.path(),
            vec![group_entry("render", crate::device_groups::State::Complete)],
        );
        if mode == "account" {
            host.account = "replacement".to_owned();
        }
        if mode == "group" {
            host.gid = 108;
        }
        let opts = Options {
            disable: mode == "disable",
            ..Options::default()
        };
        fx.assert_ok(&opts, &mut host);
        assert!(host.render);
        assert!(crate::device_groups::read_record(fx.path(), owner)
            .unwrap()
            .is_some());
        assert!(!host
            .base
            .changes
            .iter()
            .any(|call| call.contains("gpasswd")));
    }
}

#[test]
fn interrupted_uninstall_cannot_authorize_deleting_a_later_membership() {
    let fx = UninstallFixture::bare();
    let mut host = group_fixture(
        fx.path(),
        vec![group_entry("render", crate::device_groups::State::Complete)],
    );
    host.fail_delete = true;
    let (status, output) = run_with_host(fx.path(), &Options::default(), &mut host);
    assert_ne!(status, 0, "{output}");
    assert!(host.render);
    assert_eq!(
        crate::device_groups::read_record(fx.path(), owner)
            .unwrap()
            .unwrap()
            .entries[0]
            .state,
        crate::device_groups::State::Pending
    );
}

#[test]
fn damaged_device_group_provenance_does_not_abort_the_rest_of_uninstall() {
    let fx = UninstallFixture::bare();
    let mut host = group_fixture(
        fx.path(),
        vec![group_entry("render", crate::device_groups::State::Complete)],
    );
    fx.write_mode(crate::device_groups::RECORD, b"damaged", 0o600);
    let output = fx.assert_ok(&opts_purge(), &mut host);
    assert!(host.audio && host.render);
    assert_eq!(fx.read(crate::device_groups::RECORD), b"damaged");
    assert!(!host
        .base
        .changes
        .iter()
        .any(|call| call.contains("gpasswd")));
    assert!(!fx.exists("/var/lib/seeddesk/artifact"));
    assert!(output.contains("damaged record for review"));
}

#[test]
fn undeclared_or_malformed_provider_records_refuse_without_changes() {
    for record in [
        r#"{"version":1,"entries":[{"provider":"foreign-provider","replaced":"apport-core-dump-handler","automatic":false,"state":"complete"}]}"#,
        r#"{"version":1,"entries":[{"provider":"systemd-coredump","replaced":"foreign-replaced","automatic":false,"state":"complete"}]}"#,
        r#"{"version":1,"entries":[{"provider":"-option","replaced":"apport-core-dump-handler","automatic":false,"state":"complete"}]}"#,
        r#"{"version":1,"entries":[{"provider":"systemd-coredump","replaced":"apport-core-dump-handler","automatic":"false","state":"complete"}]}"#,
        r#"{"version":1,"entries":[{"provider":"systemd-coredump","provider":"foreign-provider","replaced":"apport-core-dump-handler","automatic":false,"state":"complete"}]}"#,
        r#"{"version":1,"entries":[{"provider":"systemd-coredump","replaced":"apport-core-dump-handler","automatic":false,"state":"complete","unknown":true}]}"#,
        r#"{"version":1,"entries":[{"provider":"systemd-coredump","replaced":"apport-core-dump-handler","automatic":false,"state":"complete"},{"provider":"systemd-coredump","replaced":"apport-core-dump-handler","automatic":false,"state":"complete"}]}"#,
    ] {
        let fx = UninstallFixture::installed();
        fx.replacement_record("complete", false);
        fx.write(providers::RECORD, record);
        let printed = fx.assert_refuses_unchanged(&Options::default(), &mut fx.model());
        assert!(printed.contains("Cannot restore the previous crash handler safely"));
    }
}

#[test]
fn crash_handler_restoration_follows_claim_removal_and_precedes_record_removal() {
    for automatic in [false, true] {
        let fx = UninstallFixture::installed();
        fx.replacement_record("complete", automatic);
        fx.write(DPKG_STATUS, DPKG_INSTALL_CLAIM);
        let mut host = fx.model();
        host.simulation = "Purg seeddesk-host-install\n".to_owned();
        host.provider_simulation =
            "Remv systemd-coredump [1]\nInst apport-core-dump-handler (1)\n".to_owned();
        let before = fx.tree();
        let printed = fx.assert_ok(&opts_dry_run(), &mut host);
        assert!(
            printed.contains("restore apport-core-dump-handler and purge only systemd-coredump")
        );
        assert_eq!(fx.tree(), before);
        assert!(host.changes.is_empty());

        fx.assert_ok(&opts_purge(), &mut host);
        let apt: Vec<_> = host
            .changes
            .iter()
            .filter(|call| call.starts_with(APT))
            .collect();
        assert_eq!(apt.len(), 2);
        assert!(apt[0].contains("purge -- seeddesk-host-install"));
        assert!(apt[1].contains("install --purge"));
        assert!(apt[1].ends_with("-- apport-core-dump-handler systemd-coredump-"));
        assert_eq!(apt[1].contains("--mark-auto"), automatic);
        assert!(!fx.exists(providers::RECORD));
    }
}

#[test]
fn crash_handler_retention_and_missing_provenance_authorize_no_replacement() {
    for options in [opts_keep_packages(), opts_disable()] {
        let fx = UninstallFixture::installed();
        fx.write(providers::RECORD, b"damaged");
        let mut host = fx.model();
        fx.assert_ok(&options, &mut host);
        assert!(fx.exists(providers::RECORD));
        assert!(!host.changes.iter().any(|call| call.starts_with(APT)));
    }
    let fx = UninstallFixture::installed();
    fx.write(
        DPKG_STATUS,
        b"Package: systemd-coredump\nStatus: install ok installed\n",
    );
    let mut host = fx.model();
    fx.assert_ok(&Options::default(), &mut host);
    assert!(!host.changes.iter().any(|call| call.starts_with(APT)));
}

#[test]
fn damaged_uncertain_or_overbroad_crash_handler_restoration_refuses_without_changes() {
    for kind in ["pending", "damaged", "unknown", "extra-removal", "unsafe"] {
        let fx = UninstallFixture::installed();
        fx.replacement_record(
            if kind == "pending" {
                "pending"
            } else {
                "complete"
            },
            false,
        );
        let mut host = fx.model();
        match kind {
            "damaged" => fx.write(providers::RECORD, b"not JSON"),
            "unknown" => fx.write(
                providers::RECORD,
                br#"{"version":1,"entries":[],"new":true}"#,
            ),
            "extra-removal" => {
                host.provider_simulation = "Remv systemd-coredump\nPurg desktop\n".to_owned()
            }
            "unsafe" => fx.chmod(providers::RECORD, 0o644),
            _ => {}
        }
        let printed = fx.assert_refuses_unchanged(&opts_purge(), &mut host);
        assert!(printed.contains("Cannot restore the previous crash handler safely"));
    }
}

#[test]
fn failed_crash_handler_restoration_keeps_the_record_and_private_runtime_for_retry() {
    let fx = UninstallFixture::installed();
    fx.replacement_record("complete", true);
    fx.write("/var/lib/seeddesk/artifact/fixture", b"keep runtime");
    let mut host = fx.model();
    host.fail = Some("install --purge".to_owned());
    let (status, printed) = fx.run(&opts_purge(), &mut host);
    assert_eq!(status, 1, "{printed}");
    assert!(fx.exists(providers::RECORD));
    assert!(fx.exists("/var/lib/seeddesk/artifact/fixture"));
}

#[test]
fn actual_apt_restoration_actions_cannot_remove_another_package() {
    let text = "VERSION 2\nAPT::Architecture=amd64\n\nsystemd-coredump 1 > - **REMOVE**\napport-core-dump-handler - < 1 /cache/provider.deb\n";
    providers::guard_removals(text, "systemd-coredump").unwrap();
    for text in [
        format!("{text}desktop 1 > - **REMOVE**\n"), // atomic-write: exempt APT protocol data, never a shell command
        "VERSION 1\n".to_owned(),
        "VERSION 3\n\n".to_owned(),
        "VERSION 2\n\nbroken\n".to_owned(),
        "VERSION 2\nno-delimiter".to_owned(),
    ] {
        assert!(providers::guard_removals(&text, "systemd-coredump").is_err());
    }
}

#[test]
fn crash_transaction_dependency_is_removed_after_restoration_but_preexisting_package_stays() {
    for (preexisting, still_needed) in [(false, false), (true, false), (false, true)] {
        let fx = UninstallFixture::installed();
        fx.replacement_record("complete", false);
        let mut host = DependencyModel::new(fx.path(), dpkg_fixture());
        host.add(CLAIMS[1], "1-1", false, false);
        host.add("systemd-coredump", "1-1", true, false);
        host.add("python3-zstandard", "0.22.0-1build1", true, false);
        host.add("stock", "1-1", true, false);
        host.add("apport", "1-1", false, false);
        host.requires(CLAIMS[1], &["systemd-coredump"]);
        host.requires("apport", &["apport-core-dump-handler", "python3-zstandard"]);
        host.requires("apport", &["apport-core-dump-handler", "systemd-coredump"]);
        if still_needed {
            host.requires("stock", &["python3-zstandard"]);
        }
        host.model.provider_simulation =
            "Remv systemd-coredump [1-1]\nInst apport-core-dump-handler (1-1)\n".to_owned();
        // The before/after recorder excludes the deliberate provider and all
        // names present before the replacement transaction.
        let packages = if preexisting {
            BTreeMap::new()
        } else {
            BTreeMap::from([("python3-zstandard", "0.22.0-1build1")])
        };
        host.record_versions(&packages);
        host.publish();
        let inventory = host.inventory();
        let before_restoration = host.plan(&inventory, &[CLAIMS[1].to_owned()], None);
        assert!(before_restoration.order.is_empty());
        if !preexisting {
            assert!(before_restoration.decisions[0]
                .reason
                .contains("native solver would install another package"));
        }
        let before = fx.tree();
        for dry_run in [true, false] {
            let (status, printed) = host.run_tty(
                &Options {
                    dry_run,
                    yes: true,
                    ..Default::default()
                },
                b"",
            );
            assert_eq!(status, 0, "{printed}");
            assert_eq!(
                printed.contains("Remove dependency package python3-zstandard (0.22.0-1build1)"),
                !preexisting && !still_needed,
                "{printed}"
            );
            if still_needed {
                assert!(
                    printed.contains("Keep dependency package python3-zstandard (0.22.0-1build1)")
                );
                assert!(printed.contains("removal breaks dependency required by stock"));
            }
            if dry_run {
                assert_eq!(fx.tree(), before);
                assert!(host.model.changes.is_empty());
            }
        }
        assert_eq!(
            host.installed.contains_key("python3-zstandard"),
            preexisting || still_needed
        );
        assert!(host.installed.contains_key("stock"));
        assert!(host.installed.contains_key("apport-core-dump-handler"));
        assert!(!host.installed.contains_key("systemd-coredump"));
        let apt: Vec<_> = host
            .model
            .changes
            .iter()
            .filter(|call| call.starts_with(APT))
            .collect();
        assert_eq!(apt.len(), if preexisting || still_needed { 2 } else { 3 });
        assert!(apt[0].ends_with("-- seeddesk-host-install"));
        assert!(apt[1].ends_with("-- apport-core-dump-handler systemd-coredump-"));
        if !preexisting && !still_needed {
            assert!(apt[2].ends_with("-- python3-zstandard"));
        }
        let cache_updates: Vec<_> = host
            .model
            .changes
            .iter()
            .enumerate()
            .filter(|(_, call)| call.trim() == dependencies::linker_cache_tool(Backend::Dpkg))
            .collect();
        assert_eq!(
            cache_updates.len(),
            usize::from(!preexisting && !still_needed)
        );
        if let Some((index, _)) = cache_updates.first() {
            let removal = host
                .model
                .changes
                .iter()
                .position(|call| call.ends_with("-- python3-zstandard"))
                .unwrap();
            assert!(*index > removal);
        }
        assert!(!fx.exists(dependencies::RECORD));
        assert!(!fx.exists(providers::RECORD));
    }
}

#[test]
fn recorded_dependency_cleanup_keeps_changed_manual_stock_needed_and_held_packages() {
    for fixture in dependency_fixtures() {
        let fx = UninstallFixture::installed();
        let mut host = DependencyModel::new(fx.path(), fixture);
        for name in [
            "leaf", "top", "manual", "upgraded", "stock", "needed", "held", "consumer", CLAIMS[1],
        ] {
            host.add(name, "1-1", true, name == "held");
        }
        host.add("manual", "1-1", false, false);
        host.add("upgraded", "2-1", true, false);
        host.requires(CLAIMS[1], &["top"]);
        host.requires("top", &["leaf"]);
        host.requires("consumer", &["needed"]);
        host.record(&[
            "leaf", "top", "manual", "upgraded", "needed", "held", "absent",
        ]);
        host.publish();
        let (status, printed) = host.run_tty(&opts_dry_run(), b"yes\n");
        assert_eq!(status, 0, "{printed}");
        for name in ["leaf", "top"] {
            assert!(
                printed.contains(&format!("Remove dependency package {name}")),
                "{printed}"
            );
        }
        for (name, reason) in [
            ("manual", "marked manual"),
            ("upgraded", "version changed"),
            ("needed", "native dependency check"),
            ("held", "held"),
            ("absent", "already absent"),
        ] {
            assert!(
                printed.contains(&format!("Keep dependency package {name}"))
                    && printed.contains(reason),
                "{printed}"
            );
        }
        assert!(printed.contains("pre-existing and unrecorded packages are never removal targets"));
        assert!(host.model.changes.is_empty());
        assert!(host.installed.contains_key("leaf"));
        let (status, printed) = host.run_tty(
            &Options {
                yes: true,
                ..Default::default()
            },
            b"",
        );
        assert_eq!(status, 0, "{printed}");
        for name in ["leaf", "top", CLAIMS[1]] {
            assert!(!host.installed.contains_key(name), "{printed}");
        }
        for name in ["manual", "upgraded", "stock", "needed", "held", "consumer"] {
            assert!(host.installed.contains_key(name), "{printed}");
        }
        assert!(host.calls.iter().all(|args| !args.iter().any(|arg| [
            "autoremove",
            "--recursive",
            "--cascade",
            "--nodeps",
            "-Rn",
            "-Rns"
        ]
        .contains(&arg.as_str()))));
    }
}

#[test]
fn projected_dependency_removal_cannot_add_installations_or_broaden_targets() {
    for extra in [
        "Inst foreign-provider (1-1)\n",
        "Inst apport-core-dump-handler (2-1)\n",
        "Purg foreign\n",
        "Remv leaf\n",
    ] {
        let fx = UninstallFixture::bare();
        fx.replacement_record("complete", false);
        let replacement = providers::read(&fx.root()).unwrap().unwrap();
        let mut host = DependencyModel::new(fx.path(), dpkg_fixture());
        host.add("systemd-coredump", "1-1", true, false);
        host.add("leaf", "1-1", true, false);
        host.record(&["leaf"]);
        host.publish();
        host.model.provider_simulation =
            "Remv systemd-coredump [1-1]\nInst apport-core-dump-handler (1-1)\n".to_owned();
        let inventory = host.inventory();
        let restoration = replacement.simulate(&mut host, &[]).unwrap();
        host.projection_extra = extra.to_owned();
        let plan = host.plan(&inventory, &[], Some((&replacement, &restoration)));
        assert!(plan.order.is_empty(), "{extra}");
        assert!(!plan.decisions[0].remove);
        assert!(host.model.changes.is_empty());
        assert!(host.installed.contains_key("leaf"));
    }
}

#[test]
fn dependency_needed_after_restoration_is_kept_by_the_live_check() {
    let fx = UninstallFixture::bare();
    fx.replacement_record("complete", false);
    let replacement = providers::read(&fx.root()).unwrap().unwrap();
    let mut host = DependencyModel::new(fx.path(), dpkg_fixture());
    for name in ["systemd-coredump", "leaf", "consumer"] {
        host.add(name, "1-1", true, false);
    }
    host.record(&["leaf"]);
    host.publish();
    host.model.provider_simulation =
        "Remv systemd-coredump [1-1]\nInst apport-core-dump-handler (1-1)\n".to_owned();
    let inventory = host.inventory();
    let restoration = replacement.simulate(&mut host, &[]).unwrap();
    let plan = host.plan(&inventory, &[], Some((&replacement, &restoration)));
    assert_eq!(plan.order, ["leaf"]);
    replacement.apply(&mut host).unwrap();
    host.requires("consumer", &["leaf"]);
    let completed = host.apply_plan(&inventory, &plan).unwrap();
    assert!(host.installed.contains_key("leaf"));
    assert!(completed[0].contains("removal breaks dependency required by consumer"));
    assert!(!host
        .model
        .changes
        .iter()
        .any(|call| call.contains("ldconfig")));
}

#[test]
fn dependency_removal_guard_calls_the_running_maintenance_controller() {
    // An account-mode host has no legacy root controller for the guard hook.
    let fx = UninstallFixture::bare();
    let mut host = DependencyModel::new(fx.path(), dpkg_fixture());
    host.controller = crate::locations::MAINTENANCE_CONTROLLER_PATH;
    host.add("first", "1-1", true, false);
    host.record(&["first"]);
    host.publish();
    let inventory = host.inventory();
    let plan = host.plan(&inventory, &[], None);
    assert_eq!(plan.order, ["first"]);
    host.apply_plan(&inventory, &plan).unwrap();
    let removal = &host.model.changes[0];
    let maintenance = crate::locations::MAINTENANCE_CONTROLLER_PATH;
    assert!(
        removal.contains(&format!(
            "DPkg::Pre-Install-Pkgs::={maintenance} --seeddesk-apt-dependency-guard first"
        )),
        "{removal}"
    );
    assert!(!removal.contains("/opt/seeddesk/seeddeskctl"), "{removal}");
}

#[test]
fn partial_dependency_removal_refreshes_the_cache_only_after_a_success() {
    for fixture in dependency_fixtures() {
        for failed in ["first", "second"] {
            let fx = UninstallFixture::bare();
            let mut host = DependencyModel::new(fx.path(), fixture);
            for name in ["first", "second"] {
                host.add(name, "1-1", true, false);
            }
            host.record(&["first", "second"]);
            host.publish();
            let inventory = host.inventory();
            let plan = host.plan(&inventory, &[], None);
            assert_eq!(plan.order, ["first", "second"]);
            host.model.fail = Some(format!("-- {failed}"));
            let error = host.apply_plan(&inventory, &plan).unwrap_err();
            assert!(error
                .to_string()
                .contains("injected package removal failure"));
            assert!(host.installed.contains_key("second"));
            assert_eq!(host.installed.contains_key("first"), failed == "first");
            let cache_updates: Vec<_> = host
                .model
                .changes
                .iter()
                .filter(|call| call.trim() == dependencies::linker_cache_tool(fixture.backend))
                .collect();
            assert_eq!(cache_updates.len(), usize::from(failed == "second"));
            if failed == "second" {
                assert!(host.model.changes[0].ends_with("-- first"));
                assert_eq!(
                    host.model.changes[1].trim(),
                    dependencies::linker_cache_tool(fixture.backend)
                );
            }
            assert!(fx.exists(dependencies::RECORD));
        }
    }
}

#[test]
fn alternate_dependency_providers_are_checked_sequentially_and_one_survives() {
    for fixture in dependency_fixtures() {
        let fx = UninstallFixture::bare();
        let mut host = DependencyModel::new(fx.path(), fixture);
        for name in ["provider-a", "provider-b", "consumer"] {
            host.add(name, "1-1", true, false);
        }
        host.requires("consumer", &["provider-a", "provider-b"]);
        host.record(&["provider-a", "provider-b"]);
        host.publish();
        let inventory = host.inventory();
        let plan = host.plan(&inventory, &[], None);
        assert_eq!(plan.order, ["provider-a"]);
        assert!(plan
            .decisions
            .iter()
            .any(|d| d.name == "provider-b" && !d.remove));
        let completed = host.apply_plan(&inventory, &plan).unwrap();
        assert!(!host.installed.contains_key("provider-a"));
        assert!(host.installed.contains_key("provider-b"));
        assert_eq!(
            completed,
            [
                "Removed dependency package provider-a",
                "Refreshed the linker cache after removing dependency packages"
            ]
        );
    }
}

#[test]
fn lost_dependency_provenance_and_broadened_solver_plans_keep_dependencies() {
    for fixture in dependency_fixtures() {
        let fx = UninstallFixture::bare();
        let mut host = DependencyModel::new(fx.path(), fixture);
        host.add("leaf", "1-1", true, false);
        host.publish();
        let inventory = host.inventory();
        for data in [
            None,
            Some("{bad"),
            Some("{\"version\":2,\"backend\":\"other\",\"packages\":{}}"),
            Some("{\"version\":1,\"backend\":\"dpkg\",\"packages\":{\"leaf\":\"1-1\",\"leaf\":\"2-1\"}}"),
        ] {
            if let Some(data) = data {
                fx.write_mode(dependencies::RECORD, data, 0o600);
            }
            let plan = host.plan(&inventory, &[], None);
            assert!(plan.order.is_empty());
            assert!(plan
                .notice
                .as_deref()
                .unwrap()
                .contains("Keep unrecorded dependencies"));
        }
        fx.remove_file(dependencies::RECORD);
        host.record(&["leaf"]);
        host.extra_removal = true;
        let plan = host.plan(&inventory, &[], None);
        assert!(plan.order.is_empty());
        assert!(plan.decisions[0]
            .reason
            .contains("outside the reviewed names"));
        assert!(host.installed.contains_key("leaf"));
    }
}

#[test]
fn retained_packages_keep_dependency_provenance_without_querying_it() {
    for fixture in dependency_fixtures() {
        for options in [
            Options {
                keep_packages: true,
                yes: true,
                ..Default::default()
            },
            Options {
                disable: true,
                yes: true,
                ..Default::default()
            },
        ] {
            let fx = UninstallFixture::installed();
            let mut host = DependencyModel::new(fx.path(), fixture);
            host.add("leaf", "1-1", true, false);
            host.add(CLAIMS[1], "1-1", false, false);
            host.record(&["leaf"]);
            host.publish();
            let (status, output) = host.run_tty(&options, b"");
            assert_eq!(status, 0, "{output}");
            assert!(host.calls.is_empty());
            assert!(fx.exists(dependencies::RECORD));
            assert!(host.installed.contains_key("leaf"));
            assert!(host.installed.contains_key(CLAIMS[1]));
        }
    }
}

#[test]
fn apt_dependency_action_guard_refuses_replacement_installs() {
    let removal = "VERSION 2\n\nleaf 1-1 > - **REMOVE**\n";
    providers::guard_removals(removal, "leaf").unwrap();
    dependencies::guard_no_install(removal).unwrap();
    let replacement = "VERSION 2\n\nleaf 1-1 > - **REMOVE**\nprovider - < 1-1 /tmp/provider.deb\n";
    assert!(dependencies::guard_no_install(replacement).is_err());
    assert!(
        providers::guard_removals("VERSION 2\n\nforeign 1-1 > - **REMOVE**\n", "leaf").is_err()
    );
}

#[test]
fn dependency_removal_rechecks_manual_marks_versions_and_holds_after_planning() {
    for fixture in dependency_fixtures() {
        for (version, automatic, held, reason) in [
            ("1-1", false, false, "marked manual"),
            ("2-1", true, false, "version changed"),
            ("1-1", true, true, "held"),
        ] {
            let fx = UninstallFixture::bare();
            let mut host = DependencyModel::new(fx.path(), fixture);
            host.model
                .pacman_config
                .insert("HoldPkg".to_owned(), String::new());
            host.add("held", "1-1", true, false);
            host.record(&["held"]);
            host.publish();
            let inventory = host.inventory();
            let plan = host.plan(&inventory, &[], None);
            assert_eq!(plan.order, ["held"]);
            host.add("held", version, automatic, held);
            if held {
                host.model
                    .pacman_config
                    .insert("HoldPkg".to_owned(), "held\n".to_owned());
            }
            host.publish();
            let completed = host.apply_plan(&inventory, &plan).unwrap();
            assert!(host.installed.contains_key("held"));
            assert!(completed[0].contains(reason), "{completed:?}");
            assert!(host.model.changes.is_empty());
        }
    }
}

#[test]
fn account_mode_root_plan_removes_new_installation_evidence_and_retains_pending_data() {
    let removed = [
        "/var/lib/seeddesk/maintenance/seeddeskctl",
        "/var/lib/seeddesk/broker-launch-mode-v1",
        "/var/lib/seeddesk/migration-anchor-v1",
        "/var/lib/seeddesk/artifact/.account-migration-nonce-v1",
        "/var/lib/seeddesk/seeddesk-account-switch-fixture/staged",
    ];
    let retained = [
        "/var/lib/seeddesk/legacy-copy-snapshots-v1",
        "/var/lib/seeddesk/legacy-data-fixture/state/desktop.json",
    ];
    for purge in [false, true] {
        let fx = UninstallFixture::installed();
        for path in removed.iter().chain(&retained) {
            fx.write(path, b"installed evidence");
        }
        let options = Options {
            purge,
            ..Options::default()
        };
        assert_eq!(fx.run_fresh(&options).0, 0);
        for path in removed {
            assert!(!fx.at_exists(path), "{path}");
        }
        for path in retained {
            assert_eq!(fx.at_exists(path), !purge, "{path}");
        }
    }
}

#[test]
fn account_removal_uses_one_confirmation_and_preserves_the_selected_level() {
    let options = Options {
        purge: true,
        keep_packages: true,
        ..Options::default()
    };
    assert_eq!(
        options.account_arguments(true),
        ["--yes", "--dry-run", "--purge"]
    );
    assert_eq!(options.account_arguments(false), ["--yes", "--purge"]);
    assert_eq!(
        opts_disable().account_arguments(false),
        ["--yes", "--disable"]
    );
}

#[test]
fn native_host_commands_close_unrelated_caller_descriptors() {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    let file = File::open("/dev/null").unwrap();
    let descriptor = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_DUPFD, 100) };
    assert!(descriptor >= 100);
    let _inherited = unsafe { OwnedFd::from_raw_fd(descriptor) };
    let mut host = SystemHost;
    // descriptor-path: in-process the child shell checks its own table: the parent's descriptor
    // must be absent there
    let command = format!("test ! -e /proc/self/fd/{descriptor} || exit 1; printf isolated");
    assert_eq!(
        host.command("/bin/sh", &["-c", &command], false).unwrap(),
        "isolated"
    );
}

#[test]
fn dnf_claims_are_discovered_by_database_with_versionlock_and_excludepkgs_holds() {
    let fx = UninstallFixture::bare();
    let r = fx.root();
    let mut host = DnfHost::new(
        "seeddesk-host-development\t2.0-sha256.b\tUser\nseeddesk-host-install\t2.0-sha256.a\tUser\nunrequested\t1-1\tUser\n",
        "# Added by 'versionlock add' command\nPackage name: seeddesk-host-dev*\nevr = 0:2.0-sha256.b\n\n",
        "best = 1\nexcludepkgs = kernel*, other\nexclude = kernel*, other\n",
    );
    assert_eq!(packages::inventory(&r, &mut host).unwrap(), None);
    assert!(host.calls.is_empty(), "no database, no native query");
    fx.write("/usr/lib/sysimage/rpm/rpmdb.sqlite", "fixture rpm database");
    let observed = packages::inventory(&r, &mut host).unwrap().unwrap();
    assert_eq!(observed.backend, Backend::Dnf);
    assert_eq!(observed.database, "/usr/lib/sysimage/rpm/rpmdb.sqlite");
    assert_eq!(
        observed.claims,
        [
            packages::Claim {
                name: CLAIMS[0].to_owned(),
                version: Some("2.0-sha256.b".to_owned()),
                installed: true,
                held: true,
            },
            packages::Claim {
                name: CLAIMS[1].to_owned(),
                version: Some("2.0-sha256.a".to_owned()),
                installed: true,
                held: false,
            },
        ]
    );
    assert!(Backend::Dnf
        .hold_hint(CLAIMS[0])
        .contains("dnf versionlock list"));
    // An exclude protects a claim as well.
    let mut host = DnfHost::new(
        "seeddesk-host-install\t2.0-sha256.a\tUser\n",
        "",
        "excludepkgs = seeddesk-host-i*\n",
    );
    let observed = packages::inventory(&r, &mut host).unwrap().unwrap();
    assert!(observed.claims[0].held);
    for (rows, locks) in [
        ("seeddesk-host-install 2.0 User\n", ""),
        ("seeddesk-host-install\t2.0-1-1\tUser\n", ""),
        (
            "seeddesk-host-install\t2.0-1\tUser\n",
            "Package name: a b\n",
        ),
        (
            "seeddesk-host-install\t2.0-1\tUser\nseeddesk-host-install\t2.0-2\tUser\n",
            "",
        ),
    ] {
        let mut host = DnfHost::new(rows, locks, "");
        assert!(
            packages::inventory(&r, &mut host).is_err(),
            "{rows:?} {locks:?}"
        );
    }
}

#[test]
fn dnf_removal_tests_a_transaction_and_names_only_removed_packages() {
    let inventory = packages::Inventory {
        backend: Backend::Dnf,
        database: "/usr/lib/sysimage/rpm/rpmdb.sqlite".to_owned(),
        claims: Vec::new(),
    };
    let claims = [CLAIMS[0].to_owned(), CLAIMS[1].to_owned()];
    assert_eq!(Backend::Dnf.removal_tool(), "/usr/bin/dnf");
    assert_eq!(
        Backend::Dnf.removal_arguments(&inventory, &claims, true),
        [
            "--assumeyes",
            "--setopt=tsflags=test",
            "remove",
            "--no-autoremove",
            CLAIMS[0],
            CLAIMS[1]
        ]
    );
    assert_eq!(
        Backend::Dnf.removal_arguments(&inventory, &claims, false),
        [
            "--assumeyes",
            "remove",
            "--no-autoremove",
            CLAIMS[0],
            CLAIMS[1]
        ]
    );
    let table = "Package                    Arch    Version          Repository      Size\nRemoving:\n seeddesk-host-development x86_64  2.0-sha256.b     @commandline   0.0   B\n seeddesk-host-install     x86_64  2.0-sha256.a     @commandline 1.2 MiB\nRemoving dependent packages:\n consumer                  noarch  1-1              @System        0.0   B\n\nTransaction Summary:\n Removing:           3 packages\n";
    assert_eq!(
        Backend::Dnf.removal_targets(table).unwrap(),
        [CLAIMS[0], CLAIMS[1], "consumer"]
    );
    assert!(Backend::Dnf
        .validate_removal_targets(&Backend::Dnf.removal_targets(table).unwrap(), &claims)
        .is_err());
    assert!(Backend::Dnf
        .removal_targets("Nothing to do.\n")
        .unwrap()
        .is_empty());
    for refused in [
        "Removing:\n seeddesk-host-install x86_64 1 @System 0 B\nInstalling dependencies:\n provider x86_64 1 fedora 1 B\n",
        "Downgrading:\n seeddesk-host-install x86_64 1 @System 0 B\n",
        " seeddesk-host-install x86_64 1 @System 0 B\n",
        "Removing:\n -y x86_64 1 @System 0 B\n",
    ] {
        let error = Backend::Dnf.removal_targets(refused).unwrap_err();
        let message = Backend::Dnf.simulation_failure(&error);
        assert!(message.contains("--keep-packages"), "{message}");
    }
    let error = Backend::Dnf
        .removal_targets("Removing:\n a x 1 r 0\nUpgrading:\n b x 1 r 0\n")
        .unwrap_err();
    assert!(Backend::Dnf
        .simulation_failure(&error)
        .contains("would change other packages"));
    assert_eq!(
        dependencies::linker_cache_tool(Backend::Dnf),
        "/usr/bin/ldconfig"
    );
}

#[test]
fn dnf_removes_recorded_dependencies_that_require_each_other_together_and_nothing_else() {
    let fx = UninstallFixture::bare();
    let r = fx.root();
    let recorded = [
        "cairo-devel",
        "freetype-devel",
        "glfw",
        "harfbuzz-devel",
        "leaf",
        "shared",
    ];
    let packages: BTreeMap<_, _> = recorded.iter().map(|name| (*name, "1-1")).collect();
    write_dependency_record(&r, "dnf", &packages);
    let mut host = DnfDependencyHost {
        installed: recorded.iter().map(|name| (*name, "Dependency")).collect(),
        // freetype-devel and harfbuzz-devel require each other; the person's
        // own package keeps the shared dependency.
        requires: BTreeMap::from([
            ("cairo-devel", vec!["freetype-devel", "glfw"]),
            ("freetype-devel", vec!["harfbuzz-devel"]),
            ("harfbuzz-devel", vec!["freetype-devel"]),
            ("own-tool", vec!["shared"]),
        ]),
        removals: Vec::new(),
    };
    host.installed.insert("own-tool", "User");
    let inventory = packages::Inventory {
        backend: Backend::Dnf,
        database: "/usr/lib/sysimage/rpm/rpmdb.sqlite".to_owned(),
        claims: Vec::new(),
    };
    let plan = dependencies::plan(&r, &inventory, &[], None, &mut host);
    assert_eq!(
        plan.order,
        [
            "cairo-devel",
            "freetype-devel",
            "harfbuzz-devel",
            "glfw",
            "leaf"
        ]
    );
    let reasons: BTreeMap<_, _> = plan
        .decisions
        .iter()
        .map(|decision| {
            (
                decision.name.as_str(),
                (decision.remove, decision.reason.as_str()),
            )
        })
        .collect();
    assert!(
        reasons["harfbuzz-devel"].0
            && reasons["harfbuzz-devel"]
                .1
                .contains("together with freetype-devel")
    );
    assert!(!reasons["shared"].0);
    assert!(
        reasons["shared"]
            .1
            .contains("also selected own-tool, which stays"),
        "{}",
        reasons["shared"].1
    );
    let mut completed = Vec::new();
    dependencies::apply(&r, &inventory, &plan, &mut host, &mut completed).unwrap();
    assert_eq!(
        host.removals,
        [
            vec!["cairo-devel".to_owned()],
            vec!["freetype-devel".to_owned(), "harfbuzz-devel".to_owned()],
            vec!["glfw".to_owned()],
            vec!["leaf".to_owned()],
        ]
    );
    assert_eq!(
        host.installed.keys().copied().collect::<Vec<_>>(),
        ["own-tool", "shared"]
    );
    // A dependency the person marked manual after planning keeps its group.
    let mut host = DnfDependencyHost {
        installed: recorded.iter().map(|name| (*name, "Dependency")).collect(),
        requires: BTreeMap::from([
            ("freetype-devel", vec!["harfbuzz-devel"]),
            ("harfbuzz-devel", vec!["freetype-devel"]),
        ]),
        removals: Vec::new(),
    };
    let plan = dependencies::plan(&r, &inventory, &[], None, &mut host);
    host.installed.insert("harfbuzz-devel", "User");
    let mut completed = Vec::new();
    dependencies::apply(&r, &inventory, &plan, &mut host, &mut completed).unwrap();
    assert!(
        host.installed.contains_key("freetype-devel")
            && host.installed.contains_key("harfbuzz-devel")
    );
    assert!(
        completed
            .iter()
            .any(|line| line.starts_with("Kept dependency freetype-devel")),
        "{completed:?}"
    );
}

#[test]
fn dnf_dependency_reasons_mark_dependencies_automatic_and_agree_across_multilib() {
    let fx = UninstallFixture::bare();
    let r = fx.root();
    for (reason, automatic) in [
        ("Dependency", true),
        ("Weak Dependency", true),
        ("User", false),
        ("Group", false),
        ("External User", false),
    ] {
        let rows = format!("leaf\t1-1\t{reason}\nleaf\t1-1\t{reason}\n");
        let mut host = DnfHost::new(&rows, "", "");
        let observed = Backend::Dnf
            .claim_removal()
            .dependencies(&r, &mut host, &["leaf"])
            .unwrap();
        assert_eq!(observed["leaf"].automatic, automatic, "{reason}");
        assert!(observed["leaf"].installed && !observed["leaf"].held);
        assert_eq!(observed["leaf"].version.as_deref(), Some("1-1"));
    }
    let mut host = DnfHost::new("leaf\t1-1\tDependency\nleaf\t1-1\tUser\n", "", "");
    assert!(Backend::Dnf
        .claim_removal()
        .dependencies(&r, &mut host, &["leaf"])
        .is_err());
    let mut host = DnfHost::new("", "Package name: l*f\n", "");
    assert!(Backend::Dnf
        .claim_removal()
        .dependencies(&r, &mut host, &["leaf"])
        .unwrap()
        .is_empty());
}

#[test]
fn recorded_hardware_fix_drop_ins_are_removed_only_while_unchanged() {
    let fx = UninstallFixture::bare();
    assert_recorded_hardware_fix_drop_ins_behavior(&fx.root(), true);
}

#[test]
fn edited_hardware_fix_retains_record_even_under_purge_and_unchanged_removes_it() {
    let written = b"# SeedDesk hardware fix yoga\nblacklist clevo_xsm_wmi\n";
    let udev = b"# SeedDesk hardware fix yoga\nACTION==\"add\"\n";
    let record = hardware_fix_record(&[(
        "yoga",
        &[
            (
                "etc/modprobe.d/seeddesk-fix-yoga.conf",
                footprint::sha256(written),
            ),
            (
                "etc/udev/rules.d/90-seeddesk-fix-yoga.rules",
                footprint::sha256(udev),
            ),
        ],
    )]);
    for (edited_first, all_unchanged) in [(false, false), (true, false), (false, true)] {
        let fx = UninstallFixture::installed();
        fx.write_files(&[
            (
                "/etc/modprobe.d/seeddesk-fix-yoga.conf",
                if !all_unchanged && edited_first {
                    b"# edited modprobe\n"
                } else {
                    written
                },
            ),
            (
                "/etc/udev/rules.d/90-seeddesk-fix-yoga.rules",
                if !all_unchanged && !edited_first {
                    b"# edited udev\n"
                } else {
                    udev
                },
            ),
        ]);
        write_hardware_fix_record(&fx.root(), &record);
        let (status, printed) = fx.run_fresh(&opts_purge());
        assert_eq!(status, 0, "{printed}");
        assert_eq!(
            fx.exists("/etc/modprobe.d/seeddesk-fix-yoga.conf"),
            !all_unchanged && edited_first
        );
        assert_eq!(
            fx.exists("/etc/udev/rules.d/90-seeddesk-fix-yoga.rules"),
            !all_unchanged && !edited_first
        );
        assert_eq!(
            fx.exists(footprint::HARDWARE_FIXES_RECORD),
            !all_unchanged,
            "record retention must match whether any edited drop-in stays: {printed}"
        );
    }
}

#[test]
fn invalid_later_hardware_fix_entry_commits_no_earlier_rows() {
    let written = b"# SeedDesk hardware fix alpha\nblacklist clevo_xsm_wmi\n";
    let alpha_files = [(
        "etc/modprobe.d/seeddesk-fix-alpha.conf",
        footprint::sha256(written),
    )];
    let invalid_records = [
        hardware_fix_record(&[
            ("alpha", &alpha_files),
            ("zeta", &[("etc/passwd", "00".to_owned())]),
        ]),
        hardware_fix_record(&[("alpha", &alpha_files), ("ZETA_BAD", &[])]),
    ];
    for record in invalid_records {
        let fx = UninstallFixture::installed();
        let r = fx.root();
        fx.write("/etc/modprobe.d/seeddesk-fix-alpha.conf", written);
        write_hardware_fix_record(&r, &record);
        let options = opts_purge();
        let mut partial = Plan::empty(&options);
        assert!(plan_hardware_fixes(&r, &options, &mut partial).is_err());
        assert!(partial.rows.is_empty());
        assert!(!partial.keep_fix_record);

        let (status, printed) = fx.run_fresh(&options);
        assert_eq!(status, 0, "{printed}");
        assert!(printed.contains("Keep the hardware-fix drop-ins and their record for review"));
        assert_eq!(fx.read("/etc/modprobe.d/seeddesk-fix-alpha.conf"), written);
        assert!(fx.exists(footprint::HARDWARE_FIXES_RECORD));
    }
}

#[test]
fn ddc_runtime_state_is_retained_for_package_prerm() {
    let ddc_dir = concat!(
        "/",
        crate::seeddesk_location!(HOST_DDC_STATE_RELATIVE_DIRECTORY)
    );
    let ddc_grants = format!("{ddc_dir}/grants.json");
    for purge in [false, true] {
        let fx = UninstallFixture::installed();
        fx.write(&ddc_grants, b"{\"grants\":[]}\n");
        fx.write(DPKG_STATUS, DPKG_INSTALL_CLAIM);
        let options = Options {
            purge,
            ..Options::default()
        };
        let mut host = fx.model();
        let planned = plan(&fx.root(), &options, &mut host).unwrap();
        let row = plan_row(&planned, ddc_dir);
        assert!(!row.remove, "{ddc_dir} must be retained for package prerm");
        assert!(row.reason.contains("prerm"), "{}: {}", ddc_dir, row.reason);
        fx.assert_ok(&options, &mut host);
        assert_eq!(fx.read(&ddc_grants), b"{\"grants\":[]}\n");
    }
}

#[test]
fn gdm_inactive_keyfile_spelling_cannot_clear_or_merge_active_autologin() {
    for (first_path, first_body, second_path, second_body, expected_status) in [
        (
            "/etc/gdm3/custom.conf",
            "[daemon]\nAutomaticLoginEnable=true\nAutomaticLogin=fixture\n",
            "/etc/gdm3/daemon.conf",
            "[daemon]\nAutomaticLoginEnable=false\nAutomaticLogin=\n",
            75,
        ),
        (
            "/etc/gdm3/custom.conf",
            "[daemon]\nTimedLoginEnable=true\nTimedLogin=fixture\n",
            "/etc/gdm/daemon.conf",
            "[daemon]\nTimedLoginEnable=false\nTimedLogin=other\n",
            75,
        ),
        (
            "/etc/gdm3/custom.conf",
            "[daemon]\nAutomaticLoginEnable=true\nAutomaticLogin=fixture\n",
            "/etc/gdm/custom.conf",
            "[daemon]\nAutomaticLoginEnable=true\nAutomaticLogin=other\n",
            75,
        ),
        (
            "/etc/gdm3/custom.conf",
            "[daemon]\nAutomaticLoginEnable=true\n",
            "/etc/gdm3/daemon.conf",
            "[daemon]\nAutomaticLoginEnable=false\nAutomaticLogin=fixture\n",
            0,
        ),
    ] {
        let fx = UninstallFixture::installed();
        fx.write(first_path, first_body);
        fx.write(second_path, second_body);
        fx.write(ACCOUNTS_FIXTURE, "[User]\nXSession=seeddesk\n");
        let mut host = fx.model();
        let (status, printed) = fx.run(&opts_dry_run(), &mut host);
        assert_eq!(
            status, expected_status,
            "{first_path} + {second_path}: {printed}"
        );
        assert_eq!(printed.contains("autologin"), expected_status == 75);
        assert!(host.changes.is_empty());
    }
}

#[test]
fn root_state_records_follow_keep_packages_and_disable_retention_matrix() {
    let paths = [
        crate::locations::ROOT_STATES_DIRECTORY,
        crate::locations::CURRENT_ROOT_STATE_ID_PATH,
        crate::locations::ROOT_STATE_HEARTBEATS_DIRECTORY,
    ];
    for (options, should_keep) in [
        (Options::default(), false),
        (opts_purge(), false),
        (opts_keep_packages(), true),
        (
            Options {
                purge: true,
                keep_packages: true,
                ..Options::default()
            },
            true,
        ),
        (opts_disable(), true),
    ] {
        let fx = UninstallFixture::installed();
        fx.write(
            &format!(
                "{}/aaaa/state.json",
                crate::locations::ROOT_STATES_DIRECTORY
            ),
            b"{\"version\":1}",
        );
        fx.write(
            crate::locations::CURRENT_ROOT_STATE_ID_PATH,
            format!("{}\n", "a".repeat(64)),
        );
        fx.write(
            &format!(
                "{}/heartbeats-v1.json",
                crate::locations::ROOT_STATE_HEARTBEATS_DIRECTORY
            ),
            b"{\"version\":1,\"states\":{}}",
        );
        fx.write(
            &format!(
                "{}/heartbeats.lock",
                crate::locations::ROOT_STATE_HEARTBEATS_DIRECTORY
            ),
            b"",
        );
        let printed = fx.assert_ok(&options, &mut fx.model());
        for path in paths {
            assert_eq!(
                fx.exists(path),
                should_keep,
                "retention mismatch for {path} with {options:?}: {printed}"
            );
        }
        if options.keep_packages && !options.disable {
            assert!(
                printed.contains(
                    "retain saved host root-state archives and state records with the kept packages"
                ),
                "{printed}"
            );
        }
    }

    // Pending marker and leaf symlink at current-root-state-id are removed cleanly
    // on default uninstall without following the link target.
    for is_link in [false, true] {
        let fx = UninstallFixture::installed();
        let outside = fx.path().join("outside-marker");
        seeddesk_root_atomic_file::write(&outside, b"keep-me").unwrap();
        let marker = fx
            .root()
            .at(crate::locations::CURRENT_ROOT_STATE_ID_PATH)
            .unwrap();
        if is_link {
            symlink(&outside, &marker).unwrap();
        } else {
            fx.write(crate::locations::CURRENT_ROOT_STATE_ID_PATH, b"pending\n");
        }
        fx.assert_ok(&Options::default(), &mut fx.model());
        assert!(fs::symlink_metadata(&marker).is_err());
        assert_eq!(fs::read(&outside).unwrap(), b"keep-me");
    }

    // Recursive directory removal unlinks `.lock` files strictly after non-lock
    // siblings even when a lock name (e.g. `.aaa.lock`) sorts lexicographically first.
    let fx = UninstallFixture::bare();
    fx.write_files(&[
        ("/var/lib/seeddesk/root-state-heartbeats/.aaa.lock", b""),
        (
            "/var/lib/seeddesk/root-state-heartbeats/heartbeats-v1.json",
            b"{}",
        ),
        (
            "/var/lib/seeddesk/root-state-heartbeats/heartbeats.lock",
            b"",
        ),
    ]);
    let parent_dir = File::open(fx.root().at("/var/lib/seeddesk").unwrap()).unwrap();
    let mut removed = Vec::new();
    remove_at(
        &parent_dir,
        std::ffi::OsStr::new("root-state-heartbeats"),
        "/var/lib/seeddesk/root-state-heartbeats",
        &mut removed,
    )
    .unwrap();
    let idx = |suffix: &str| {
        removed
            .iter()
            .position(|item| item.ends_with(suffix))
            .unwrap_or_else(|| panic!("missing {suffix} in {removed:?}"))
    };
    assert!(idx("/heartbeats-v1.json") < idx("/.aaa.lock"));
    assert!(idx("/heartbeats-v1.json") < idx("/heartbeats.lock"));
}
