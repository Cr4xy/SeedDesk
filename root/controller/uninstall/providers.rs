//! Restoration evidence is separate from the frozen controller install record.
use super::{Host, Root, CLAIMS};
use crate::native_packages::{package_paths, Backend};
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use std::{collections::BTreeSet, os::unix::fs::MetadataExt};

pub(super) const RECORD: &str = "/var/lib/seeddesk/host-provider-replacements-v1.json";

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Replacement {
    provider: String,
    replaced: String,
    automatic: bool,
    state: State,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum State {
    Pending,
    Complete,
}

pub(super) fn read(root: &Root<'_>) -> Result<Option<Replacement>> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Record {
        version: u32,
        entries: Vec<Replacement>,
    }
    let Some(bytes) = root.read_regular(RECORD, 65536, true)? else {
        return Ok(None);
    };
    let metadata = std::fs::symlink_metadata(root.at(RECORD)?)?;
    ensure!(
        metadata.mode() & 0o077 == 0,
        "The crash-handler replacement record is not private; inspect {RECORD} before retrying"
    );
    let record: Record = serde_json::from_slice(&bytes).context("The crash-handler replacement record is damaged or unsupported; inspect it before retrying. Uninstall cannot guess which handler to restore")?;
    ensure!(record.version == 1 && record.entries.len() <= 1, "The crash-handler replacement record is damaged or unsupported; inspect {RECORD} before retrying");
    let Some(entry) = record.entries.into_iter().next() else {
        return Ok(None);
    };
    // Lost or foreign provenance never authorizes package removal. Check the
    // replacement against the controller's compiled declarations, not os-release.
    ensure!(crate::host_provider_replacements::declared(&entry.provider, &entry.replaced),
        "The crash-handler record names an undeclared replacement; inspect {RECORD} before retrying");
    ensure!(entry.state == State::Complete, "The crash-handler replacement was not recorded as completed. Inspect {RECORD} and APT's history before retrying; uninstall will not guess");
    Ok(Some(entry))
}

impl Replacement {
    pub(super) fn note(&self) -> String {
        format!("After removing SeedDesk's package claims, restore {} and purge only {} in a separate checked APT transaction. Ubuntu's own crash reporting becomes available again.", self.replaced, self.provider)
    }

    fn arguments(&self, claims: &[String], simulate: bool, controller: &str) -> Vec<String> {
        let mut args: Vec<String> = [
            "-o",
            "DPkg::Lock::Timeout=600",
            "--yes",
            "--no-auto-remove",
            "install",
            "--purge",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        if !simulate {
            let hook = format!(
                "{} --seeddesk-apt-removal-guard {}",
                controller, self.provider
            );
            args.splice(
                0..0,
                [
                    "-o".to_owned(),
                    format!("DPkg::Pre-Install-Pkgs::={hook}"),
                    "-o".to_owned(),
                    format!("DPkg::Tools::Options::{}::Version=2", controller),
                    "-o".to_owned(),
                    format!("DPkg::Tools::Options::{}::InfoFD=0", controller),
                ],
            );
        }
        if simulate {
            args.push("--simulate".to_owned());
        }
        if self.automatic {
            args.push("--mark-auto".to_owned());
        }
        args.extend([
            "--".to_owned(),
            self.replaced.clone(),
            format!("{}-", self.provider),
        ]);
        args.extend(claims.iter().map(|name| format!("{name}-")));
        args
    }

    pub(super) fn simulate(&self, host: &mut impl Host, claims: &[String]) -> Result<String> {
        ensure!(
            claims.iter().all(|name| CLAIMS.contains(&name.as_str())),
            "An unknown claim cannot authorize package removal"
        );
        let args = self.arguments(claims, true, crate::locations::MAINTENANCE_CONTROLLER_PATH);
        let text = host.command(
            package_paths::DPKG.program("apt-get"),
            &args.iter().map(String::as_str).collect::<Vec<_>>(),
            false,
        )?;
        for line in text
            .lines()
            .filter(|line| line.starts_with("Remv ") || line.starts_with("Purg "))
        {
            let name = line
                .split_whitespace()
                .nth(1)
                .context("APT could not describe a package removal")?;
            ensure!(name == self.provider || claims.iter().any(|claim| claim == name), "Restoring the crash handler would also remove {name}. Only {} may be removed after the claims are gone; nothing was restored", self.provider);
        }
        Ok(text)
    }

    /// Project the reviewed restoration and removals together without changing
    /// the host. Any installation must be exactly one the restoration already
    /// needs; dependency cleanup cannot introduce another provider or upgrade.
    pub(super) fn simulate_dependency_removal(
        &self,
        host: &mut impl Host,
        selected: &[String],
        restoration: &str,
    ) -> Result<()> {
        ensure!(
            selected.iter().all(|name| Backend::Dpkg.valid_name(name)
                && name != &self.provider
                && name != &self.replaced),
            "dependency removal overlaps the crash-handler restoration"
        );
        // A simulation runs no hook, so it names no running controller.
        let args = self.arguments(
            selected,
            true,
            crate::locations::MAINTENANCE_CONTROLLER_PATH,
        );
        let text = host.command(
            package_paths::DPKG.program("apt-get"),
            &args.iter().map(String::as_str).collect::<Vec<_>>(),
            false,
        )?;
        let installations = |text: &str| -> BTreeSet<String> {
            text.lines()
                .filter(|line| line.starts_with("Inst "))
                .map(str::to_owned)
                .collect()
        };
        ensure!(
            installations(&text) == installations(restoration),
            "native solver would change the crash-handler restoration's installations"
        );
        use super::packages::ClaimRemoval;
        let targets = Backend::Dpkg.removal_targets(&text)?;
        let mut expected: BTreeSet<_> = Backend::Dpkg
            .removal_targets(restoration)?
            .into_iter()
            .collect();
        expected.extend(selected.iter().cloned());
        ensure!(
            targets.len() == expected.len()
                && targets.into_iter().collect::<BTreeSet<_>>() == expected,
            "native solver selected packages outside the reviewed names, or omitted a target"
        );
        Ok(())
    }

    pub(super) fn apply(&self, host: &mut impl Host) -> Result<()> {
        // The planning simulation includes the claims that are still installed.
        // Here they are gone: this separate transaction may remove only the
        // replacement provider, including when retrying a partial uninstall.
        self.simulate(host, &[])?;
        let controller = host.controller()?;
        let args = self.arguments(&[], false, controller);
        host.command(
            package_paths::DPKG.program("apt-get"),
            &args.iter().map(String::as_str).collect::<Vec<_>>(),
            true,
        )?;
        Ok(())
    }
}

pub(crate) fn guard_removals(text: &str, allowed: &str) -> Result<()> {
    let mut lines = text.lines();
    ensure!(
        lines.next() == Some("VERSION 2"),
        "APT did not provide its package actions; no package removal is allowed"
    );
    ensure!(
        lines.by_ref().any(str::is_empty),
        "APT's package actions are incomplete; no package removal is allowed"
    );
    for line in lines {
        let fields: Vec<_> = line.split_whitespace().collect();
        ensure!(
            fields.len() == 5
                && Backend::Dpkg.valid_name(fields[0])
                && matches!(fields[2], "<" | ">" | "=")
                && (matches!(fields[4], "**REMOVE**" | "**CONFIGURE**")
                    || fields[4].starts_with('/')),
            "APT's package actions are unreadable; no package removal is allowed"
        );
        ensure!(
            fields[4] != "**REMOVE**" || fields[0] == allowed,
            "APT would also remove {}; only {allowed} may be removed",
            fields[0]
        );
    }
    Ok(())
}
