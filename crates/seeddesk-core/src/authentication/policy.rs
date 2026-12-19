//! Validate the policy PAM will read, with the unlock user's actual access.
use super::identity::Account;
use anyhow::Result;
use std::path::Path;
#[path = "pam_policy.rs"]
pub(crate) mod shared;
#[cfg(test)]
pub(super) use shared::rules;
pub(super) use shared::{assemble, rules_bytes};
#[cfg(test)]
use shared::{logical_lines, resolve, Rule};

pub(super) fn verify(
    path: &Path,
    confdir: Option<&Path>,
    planned: Option<&str>,
    account: &Account,
) -> Result<()> {
    Ok(shared::verify(path, confdir, planned, &account.home)?)
}
#[cfg(test)]
fn scan(
    root: &Path,
    path: &Path,
    confdir: Option<&Path>,
    planned: Option<&str>,
    account: &Account,
) -> Result<()> {
    Ok(shared::scan(root, path, confdir, planned, &account.home)?)
}
#[cfg(test)]
use std::{ffi::OsStr, fs};
#[cfg(test)]
fn verify_module(path: &Path, rule: &Rule, account: &Account) -> Result<()> {
    Ok(shared::verify_module(path, rule, &account.home)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(home: &Path) -> Account {
        Account {
            user: "fixture".into(),
            uid: 1001,
            gid: 1001,
            home: home.to_path_buf(),
        }
    }

    #[test]
    fn embedded_defaults_validate_against_fixture_host_stacks() {
        let root = tempfile::tempdir().unwrap();
        let pamd = root.path().join("etc/pam.d");
        fs::create_dir_all(&pamd).unwrap();
        for name in ["common-auth", "common-account"] {
            seeddesk_atomic_file::write(
                pamd.join(name),
                "auth required pam_unix.so\naccount required pam_unix.so\n",
            )
            .unwrap();
        }
        let private = root.path().join("var/lib/seeddesk/pam");
        let top = private.join("seeddesk-unlock");
        let account = account(root.path());
        for (_, config) in super::super::helper::DEFAULT_SERVICES {
            scan(root.path(), &top, Some(&private), Some(config), &account).unwrap();
        }
        let ubuntu = logical_lines(include_str!("../../../../config/pam/seeddesk-unlock"));
        let ubuntu_rules = rules(&ubuntu).collect::<Vec<_>>();
        assert_eq!(ubuntu_rules.len(), 2);
        assert_eq!(
            (
                ubuntu_rules[0].kind,
                ubuntu_rules[0].include,
                ubuntu_rules[0].target.to_str()
            ),
            ("auth", false, Some("pam_unix.so"))
        );
        assert_eq!(
            (
                ubuntu_rules[1].kind,
                ubuntu_rules[1].include,
                ubuntu_rules[1].target.to_str()
            ),
            ("account", true, Some("/etc/pam.d/common-account"))
        );
        for policy in [
            include_str!("../../../../config/pam/seeddesk-unlock-arch"),
            include_str!("../../../../config/pam/seeddesk-unlock-fedora"),
        ] {
            let config = logical_lines(policy);
            let rules = rules(&config).collect::<Vec<_>>();
            assert_eq!(rules.len(), 2);
            for (rule, (kind, target)) in rules
                .iter()
                .zip([("auth", "pam_unix.so"), ("account", "pam_unix.so")])
            {
                assert_eq!(rule.kind, kind);
                assert!(!rule.include);
                assert_eq!(rule.target, target);
            }
        }
    }

    #[test]
    fn every_device_default_validates_and_checks_its_account_like_the_password() {
        let root = tempfile::tempdir().unwrap();
        let pamd = root.path().join("etc/pam.d");
        fs::create_dir_all(&pamd).unwrap();
        seeddesk_atomic_file::write(
            pamd.join("common-account"),
            "account required pam_unix.so\n",
        )
        .unwrap();
        let account = account(root.path());
        let private = root.path().join("var/lib/seeddesk/pam");
        for (credential, policy, module, password) in [
            (
                "seeddesk-unlock-fingerprint",
                include_str!("../../../../config/pam/seeddesk-unlock-fingerprint"),
                "pam_fprintd.so",
                include_str!("../../../../config/pam/seeddesk-unlock"),
            ),
            (
                "seeddesk-unlock-fingerprint",
                include_str!("../../../../config/pam/seeddesk-unlock-fingerprint-arch"),
                "pam_fprintd.so",
                include_str!("../../../../config/pam/seeddesk-unlock-arch"),
            ),
            (
                "seeddesk-unlock-fingerprint",
                include_str!("../../../../config/pam/seeddesk-unlock-fingerprint-fedora"),
                "pam_fprintd.so",
                include_str!("../../../../config/pam/seeddesk-unlock-fedora"),
            ),
            (
                "seeddesk-unlock-security-key",
                include_str!("../../../../config/pam/seeddesk-unlock-security-key"),
                "pam_u2f.so",
                include_str!("../../../../config/pam/seeddesk-unlock"),
            ),
            (
                "seeddesk-unlock-security-key",
                include_str!("../../../../config/pam/seeddesk-unlock-security-key-arch"),
                "pam_u2f.so",
                include_str!("../../../../config/pam/seeddesk-unlock-arch"),
            ),
            (
                "seeddesk-unlock-security-key",
                include_str!("../../../../config/pam/seeddesk-unlock-security-key-fedora"),
                "pam_u2f.so",
                include_str!("../../../../config/pam/seeddesk-unlock-fedora"),
            ),
        ] {
            scan(
                root.path(),
                &private.join(credential),
                Some(&private),
                Some(policy),
                &account,
            )
            .unwrap();
            let config = logical_lines(policy);
            let parsed = rules(&config).collect::<Vec<_>>();
            assert_eq!(
                parsed.len(),
                2,
                "{credential}: one auth and one account rule"
            );
            assert_eq!(
                (parsed[0].kind, parsed[0].target.to_str()),
                ("auth", Some(module))
            );
            assert_eq!(parsed[1].kind, "account");
            // The device checks the account exactly as the password does.
            let password = logical_lines(password);
            assert!(rules(&password).any(|rule| rule == parsed[1]));
        }
    }

    #[test]
    fn controls_comments_continuations_and_whole_file_includes_keep_their_targets() {
        let logical = logical_lines("# auth required pam_faillock.so\\\nAUTH [success=1 default=ignore] [/security/pam_faillock.so] authfail # trailing\n-account substack nested\nauth include \\\n# discarded continuation comment\n\ncommon-auth\n@include [everything]\nsession optional pam_tally2.so\n");
        let parsed = rules(&logical).collect::<Vec<_>>();
        assert_eq!(parsed[0].target, "/security/pam_faillock.so");
        assert!(!parsed[0].include);
        assert_eq!(
            parsed[1],
            Rule {
                kind: "account",
                include: true,
                target: "nested".into()
            }
        );
        assert_eq!(
            parsed[2],
            Rule {
                kind: "auth",
                include: true,
                target: "common-auth".into()
            }
        );
        assert_eq!(
            parsed[3],
            Rule {
                kind: "@include",
                include: true,
                target: "everything".into()
            }
        );
    }

    #[test]
    fn known_silent_privilege_losses_are_refused_even_with_optional_controls() {
        let home = tempfile::tempdir().unwrap();
        let account = account(home.path());
        for module in ["pam_faillock.so", "pam_tally2.so", "pam_tally.so"] {
            let config = format!("auth optional [/security/{module}]\n");
            let rule = rules(&config).next().unwrap();
            let error = verify_module(Path::new("policy"), &rule, &account)
                .unwrap_err()
                .to_string();
            assert!(
                error.contains(module) && error.contains("policy") && error.contains("Configure")
            );
        }
        let rule = Rule {
            kind: "auth",
            include: false,
            target: "pam_ecryptfs.so".into(),
        };
        verify_module(Path::new("policy"), &rule, &account).unwrap();
        fs::create_dir(home.path().join(".ecryptfs")).unwrap();
        seeddesk_atomic_file::write(home.path().join(".ecryptfs/auto-mount"), "").unwrap();
        assert!(verify_module(Path::new("policy"), &rule, &account).is_err());
    }

    #[test]
    fn nested_includes_check_only_the_selected_management_group_and_actual_access() {
        let root = tempfile::tempdir().unwrap();
        let pamd = root.path().join("etc/pam.d");
        fs::create_dir_all(&pamd).unwrap();
        let top = pamd.join("unlock");
        let nested = pamd.join("nested");
        let leaf = pamd.join("leaf");
        seeddesk_atomic_file::write(
            &top,
            "auth include nested\naccount required pam_permit.so\n",
        )
        .unwrap();
        seeddesk_atomic_file::write(&nested, "@include leaf\n").unwrap();
        seeddesk_atomic_file::write(&leaf, "auth [default=ignore] pam_faillock.so authfail\n")
            .unwrap();
        let account = account(root.path());
        let check = || scan(root.path(), &top, None, None, &account);
        assert!(check().unwrap_err().to_string().contains("pam_faillock.so"));
        // Includes select one management group; an unused module is no loss.
        seeddesk_atomic_file::write(
            &leaf,
            b"auth required pam_permit.so # non-UTF-8 comment: \xff\naccount required pam_faillock.so\n",
        )
        .unwrap();
        check().unwrap();
        seeddesk_atomic_file::write(&leaf, "@include unlock\n").unwrap();
        assert!(check().unwrap_err().to_string().contains("cyclic"));
        assert_eq!(
            resolve(root.path(), OsStr::new("leaf"), Some(&pamd)).unwrap(),
            leaf
        );
        assert!(resolve(root.path(), OsStr::new("missing"), None).is_err());
    }
}
