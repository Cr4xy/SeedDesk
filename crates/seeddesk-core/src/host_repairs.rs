//! Repair text for neutral host needs, using the selected native backend.

use crate::host_profiles::Requirements;
use anyhow::Result;

pub fn repair_for(profile: &Requirements, needs: &[&str], reinstall: bool) -> Result<String> {
    let command = if reinstall {
        profile.reinstall_hint(needs)?
    } else {
        profile.install_hint(needs)?
    };
    if command.is_empty() {
        return Ok(String::new());
    }
    Ok(format!(
        "{command}. Verify packages: {}",
        profile.verify_hint(needs)?
    ))
}

/// A missing or unsupported profile must never invent another backend's command.
pub fn repair(needs: &[&str], reinstall: bool) -> String {
    static PROFILE: std::sync::LazyLock<std::result::Result<Requirements, String>> =
        std::sync::LazyLock::new(|| {
            crate::host_profiles::current().map_err(|error| format!("{error:#}"))
        });
    PROFILE.as_ref().map_err(|error| error.clone())
        .and_then(|profile| repair_for(profile, needs, reinstall).map_err(|error| format!("{error:#}")))
        .unwrap_or_else(|error| format!(
            "ask the administrator to install the required native packages for this host ({error:#})"
        ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host_profiles::{parse_os_release, parse_profiles};

    #[test]
    fn inapplicable_needs_have_no_repair_text() {
        let profile = parse_profiles(
            include_str!("../../../config/host-requirements.json"),
            &parse_os_release("ID=arch\n").unwrap(),
        )
        .unwrap();
        assert_eq!(
            repair_for(&profile, &["namespace-policy"], false).unwrap(),
            ""
        );
    }

    #[test]
    fn repair_commands_use_profile_providers_and_deduplicate_packages() {
        for (identity, install, reinstall, verify) in [
            (
                "ID=ubuntu\nVERSION_ID=24.04\n",
                "sudo apt install dbus-daemon libicu-dev",
                "sudo apt install --reinstall dbus-daemon libicu-dev",
                "dpkg-query -W dbus-daemon libicu-dev",
            ),
            (
                "ID=arch\n",
                "sudo pacman -Syu --needed dbus icu",
                "sudo pacman -Syu dbus icu",
                "pacman -T dbus icu",
            ),
        ] {
            let profile = parse_profiles(
                include_str!("../../../config/host-requirements.json"),
                &parse_os_release(identity).unwrap(),
            )
            .unwrap();
            let needs = [
                "private-session-bus",
                "private-session-bus",
                "locale-library",
            ];
            assert_eq!(
                repair_for(&profile, &needs, false).unwrap(),
                format!("{install}. Verify packages: {verify}")
            );
            assert_eq!(
                repair_for(&profile, &needs, true).unwrap(),
                format!("{reinstall}. Verify packages: {verify}")
            );
            assert!(repair_for(&profile, &["unknown-need"], false).is_err());
        }
    }
}
