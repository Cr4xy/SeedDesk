//! Native claim observations and narrowly scoped removal transactions.
//! Discovery uses installed databases; it never selects an os-release profile.

use super::{Host, Root, CLAIMS, CONFIG_LIMIT};
use crate::native_packages::package_paths;
use crate::native_packages::Backend;
use anyhow::{bail, ensure, Context, Result};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::CString,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

pub(super) fn native_command(program: &str, arguments: &[&str]) -> Result<Option<Command>> {
    native_command_by(program, arguments, |program| {
        crate::system_executables::first_verified_path(&[program], |path| {
            crate::system_executables::resolved_system_executable(path, "native package manager")
                .map(Some)
        })
    })
}

pub(super) fn native_command_by(
    program: &str,
    arguments: &[&str],
    verify: impl FnOnce(&str) -> Result<PathBuf>,
) -> Result<Option<Command>> {
    let Some(native) = Backend::all()
        .iter()
        .map(|backend| backend.claim_removal())
        .find(|native| native.commands().contains(&program))
    else {
        return Ok(None);
    };
    let mut command = Command::new(verify(program)?);
    command
        .args(arguments)
        .env_clear()
        .envs(native.environment().iter().copied())
        .stdin(Stdio::null());
    Ok(Some(command))
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Claim {
    pub(super) name: String,
    pub(super) version: Option<String>,
    pub(super) installed: bool,
    pub(super) held: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Dependency {
    pub(super) name: String,
    pub(super) version: Option<String>,
    pub(super) installed: bool,
    pub(super) held: bool,
    pub(super) automatic: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Inventory {
    pub(super) backend: Backend,
    pub(super) database: String,
    pub(super) claims: Vec<Claim>,
}

pub(super) fn inventory(root: &Root<'_>, host: &mut impl Host) -> Result<Option<Inventory>> {
    let mut inventories = Vec::new();
    let mut failures = Vec::new();
    for backend in Backend::all() {
        let result = backend
            .claim_removal()
            .detected(root, host)
            .and_then(|detected| {
                if detected {
                    backend.claim_inventory(root, host).map(Some)
                } else {
                    Ok(None)
                }
            });
        match result {
            Ok(Some(inventory)) => inventories.push(inventory),
            Ok(None) => {}
            Err(error) => failures.push(format!("{}: {error:#}", backend.manager())),
        }
    }
    // Co-installed managers may have unrelated databases. Prefer the one which
    // actually records our claims, without using the distribution as authority.
    let claim_databases = inventories
        .iter()
        .filter(|inventory| !inventory.claims.is_empty())
        .count();
    ensure!(claim_databases <= 1, "SeedDesk claims occur in multiple native package databases; review their ownership and remove the claims manually, or use --keep-packages");
    if claim_databases == 1 {
        return Ok(inventories
            .into_iter()
            .find(|inventory| !inventory.claims.is_empty()));
    }
    if !failures.is_empty() {
        bail!("SeedDesk could not locate its claims safely in the native package databases ({}). Repair the named package database or use --keep-packages to uninstall while retaining the claims.", failures.join("; "));
    }
    Ok(inventories.into_iter().next())
}

/// This is the sole registration of controller-only backend operations.
/// Each implementation owns inventory, hold policy, commands and diagnostics.
pub(super) trait NativeClaimRemoval: Sync {
    fn commands(&self) -> Vec<&'static str>;
    fn environment(&self) -> &'static [(&'static str, &'static str)];
    fn detected(&self, root: &Root<'_>, host: &mut dyn Host) -> Result<bool>;
    fn inventory(&self, root: &Root<'_>, host: &mut dyn Host) -> Result<Inventory>;
    fn tool(&self) -> &'static str;
    fn arguments<'a>(
        &self,
        inventory: &'a Inventory,
        claims: &'a [String],
        simulate: bool,
    ) -> Vec<&'a str>;
    fn targets(&self, text: &str) -> Result<Vec<String>>;
    fn validate_targets(&self, _targets: &[String], _claims: &[String]) -> Result<()> {
        Ok(())
    }
    fn hold_hint(&self, name: &str) -> String;
    fn repair_hint(&self) -> &'static str;
    fn manager(&self) -> &'static str;
    fn removal_note(&self, name: &str) -> String;
    fn unused_hint(&self) -> &'static str;
    fn dependencies(
        &self,
        root: &Root<'_>,
        host: &mut dyn Host,
        names: &[&str],
    ) -> Result<BTreeMap<String, Dependency>>;
    /// `controller` is the root controller running this uninstall, for a
    /// backend whose removal hook calls back into it.
    fn dependency_arguments(
        &self,
        inventory: &Inventory,
        names: &[String],
        _controller: &str,
    ) -> Vec<String> {
        self.arguments(inventory, names, false)
            .into_iter()
            .map(str::to_owned)
            .collect()
    }
    fn simulation_failure(&self, error: &anyhow::Error) -> String {
        format!("Could not simulate package claim removal: {error:#}. Repair {} (inspect {}) or use --keep-packages.", self.manager(), self.repair_hint())
    }
    /// Whether one transaction may remove several recorded dependencies the
    /// solver can only remove together, such as packages requiring each
    /// other. APT's guard hook inspects exactly one named dependency.
    fn removes_dependency_groups(&self) -> bool {
        false
    }
}

pub(super) trait ClaimRemoval {
    fn claim_removal(self) -> &'static dyn NativeClaimRemoval;
    fn claim_inventory(self, root: &Root<'_>, host: &mut impl Host) -> Result<Inventory>;
    fn removal_tool(self) -> &'static str;
    fn removal_arguments<'a>(
        self,
        inventory: &'a Inventory,
        claims: &'a [String],
        simulate: bool,
    ) -> Vec<&'a str>;
    fn removal_targets(self, text: &str) -> Result<Vec<String>>;
    fn validate_removal_targets(self, targets: &[String], claims: &[String]) -> Result<()>;
    fn hold_hint(self, name: &str) -> String;
    fn removal_repair_hint(self) -> &'static str;
    fn manager(self) -> &'static str;
    fn removal_note(self, name: &str) -> String;
    fn unused_hint(self) -> &'static str;
    fn simulation_failure(self, error: &anyhow::Error) -> String;
}

impl ClaimRemoval for Backend {
    fn claim_removal(self) -> &'static dyn NativeClaimRemoval {
        match self {
            Self::Dpkg => &DpkgRemoval,
            Self::Pacman => &PacmanRemoval,
            Self::Dnf => &DnfRemoval,
        }
    }
    fn claim_inventory(self, root: &Root<'_>, host: &mut impl Host) -> Result<Inventory> {
        self.claim_removal().inventory(root, host)
    }
    fn removal_tool(self) -> &'static str {
        self.claim_removal().tool()
    }
    fn removal_arguments<'a>(
        self,
        inventory: &'a Inventory,
        claims: &'a [String],
        simulate: bool,
    ) -> Vec<&'a str> {
        self.claim_removal().arguments(inventory, claims, simulate)
    }
    fn removal_targets(self, text: &str) -> Result<Vec<String>> {
        self.claim_removal().targets(text)
    }
    fn validate_removal_targets(self, targets: &[String], claims: &[String]) -> Result<()> {
        self.claim_removal().validate_targets(targets, claims)
    }
    fn hold_hint(self, name: &str) -> String {
        self.claim_removal().hold_hint(name)
    }
    fn removal_repair_hint(self) -> &'static str {
        self.claim_removal().repair_hint()
    }
    fn manager(self) -> &'static str {
        self.claim_removal().manager()
    }
    fn removal_note(self, name: &str) -> String {
        self.claim_removal().removal_note(name)
    }
    fn unused_hint(self) -> &'static str {
        self.claim_removal().unused_hint()
    }
    fn simulation_failure(self, error: &anyhow::Error) -> String {
        self.claim_removal().simulation_failure(error)
    }
}

struct DpkgRemoval;
impl NativeClaimRemoval for DpkgRemoval {
    fn commands(&self) -> Vec<&'static str> {
        vec![self.tool(), package_paths::DPKG.program("apt-mark")]
    }
    fn environment(&self) -> &'static [(&'static str, &'static str)] {
        &[
            ("PATH", "/usr/bin:/bin"),
            ("LC_ALL", "C"),
            ("DEBIAN_FRONTEND", "noninteractive"),
        ]
    }
    fn detected(&self, root: &Root<'_>, _host: &mut dyn Host) -> Result<bool> {
        Ok(Backend::Dpkg.database().present_at(root.path))
    }
    fn inventory(&self, root: &Root<'_>, _host: &mut dyn Host) -> Result<Inventory> {
        let database = Backend::Dpkg.database().path;
        let bytes = root
            .read_regular(database, 64 * 1024 * 1024, true)?
            .unwrap_or_default();
        let text = String::from_utf8(bytes).context("read installed package claims")?;
        Ok(Inventory {
            backend: Backend::Dpkg,
            database: database.to_owned(),
            claims: dpkg_claims(&text),
        })
    }
    fn tool(&self) -> &'static str {
        package_paths::DPKG.program("apt-get")
    }
    fn arguments<'a>(
        &self,
        _inventory: &'a Inventory,
        claims: &'a [String],
        simulate: bool,
    ) -> Vec<&'a str> {
        let mut args = vec!["-o", "DPkg::Lock::Timeout=600"];
        if simulate {
            args.push("--simulate");
        }
        args.extend(["--yes", "--no-auto-remove", "purge", "--"]);
        args.extend(claims.iter().map(String::as_str));
        args
    }
    fn targets(&self, text: &str) -> Result<Vec<String>> {
        text.lines()
            .filter(|line| line.starts_with("Remv ") || line.starts_with("Purg "))
            .map(|line| {
                line.split_whitespace()
                    .nth(1)
                    .context("apt could not describe a package removal")
                    .map(str::to_owned)
            })
            .collect()
    }
    fn hold_hint(&self, name: &str) -> String {
        format!("Run sudo apt-mark unhold {name} to release it, or use --keep-packages.")
    }
    fn repair_hint(&self) -> &'static str {
        "dpkg --audit and the apt log"
    }
    fn manager(&self) -> &'static str {
        "apt"
    }
    fn removal_note(&self, name: &str) -> String {
        format!("Remove claim package {name} and its package record with apt-get purge; dependencies require the separate provenance and checks below.")
    }
    fn unused_hint(&self) -> &'static str {
        "Afterward review sudo apt-get --simulate autoremove and sudo apt-get --simulate -o APT::AutoRemove::RecommendsImportant=false -o APT::AutoRemove::SuggestsImportant=false autoremove against the installer log. Remove only proven-new, unchanged automatic names; the lists include unrelated packages. Uninstall never runs autoremove."
    }
    fn dependencies(
        &self,
        root: &Root<'_>,
        host: &mut dyn Host,
        names: &[&str],
    ) -> Result<BTreeMap<String, Dependency>> {
        let marks = host.command(
            package_paths::DPKG.program("apt-mark"),
            &["showauto"],
            false,
        )?;
        let automatic = marks.lines().collect::<BTreeSet<_>>();
        let text = String::from_utf8(
            root.read_regular(Backend::Dpkg.database().path, 64 * 1024 * 1024, true)?
                .context("dpkg database is missing")?,
        )?;
        let mut observed = BTreeMap::new();
        for paragraph in text.split("\n\n") {
            let field = |prefix| paragraph.lines().find_map(|line| line.strip_prefix(prefix));
            let Some(name) = field("Package: ") else {
                continue;
            };
            if !names.contains(&name) {
                continue;
            }
            let status = field("Status: ").context("dpkg package state is missing")?;
            let dependency = Dependency {
                name: name.to_owned(),
                version: field("Version: ").map(str::to_owned),
                installed: status.ends_with(" ok installed"),
                held: status == "hold ok installed",
                automatic: automatic.contains(name)
                    && !automatic
                        .iter()
                        .any(|mark| mark.starts_with(&format!("{name}:"))),
            };
            ensure!(
                observed.insert(name.to_owned(), dependency).is_none(),
                "ambiguous multiarch package {name}; retain dependencies"
            );
        }
        Ok(observed)
    }
    fn dependency_arguments(
        &self,
        inventory: &Inventory,
        names: &[String],
        controller: &str,
    ) -> Vec<String> {
        let mut args: Vec<_> = self
            .arguments(inventory, names, false)
            .into_iter()
            .map(str::to_owned)
            .collect();
        // One named dependency per transaction. Inspect actual solver actions
        // under APT's native lock before dpkg can broaden the removal.
        let hook = format!("{controller} --seeddesk-apt-dependency-guard {}", names[0]);
        args.splice(
            0..0,
            [
                "-o".to_owned(),
                format!("DPkg::Pre-Install-Pkgs::={hook}"),
                "-o".to_owned(),
                format!("DPkg::Tools::Options::{controller}::Version=2"),
                "-o".to_owned(),
                format!("DPkg::Tools::Options::{controller}::InfoFD=0"),
            ],
        );
        args
    }
}

struct PacmanRemoval;
impl NativeClaimRemoval for PacmanRemoval {
    fn commands(&self) -> Vec<&'static str> {
        vec![self.tool(), package_paths::PACMAN.program("pacman-conf")]
    }
    fn environment(&self) -> &'static [(&'static str, &'static str)] {
        &[
            ("PATH", "/usr/bin:/bin"),
            ("LC_ALL", "C"),
            ("DEBIAN_FRONTEND", "noninteractive"),
        ]
    }
    fn detected(&self, root: &Root<'_>, host: &mut dyn Host) -> Result<bool> {
        if Backend::Pacman.database().present_at(root.path) {
            return Ok(true);
        }
        let pacman_conf = package_paths::PACMAN.program("pacman-conf");
        if !root.exists(pacman_conf)? {
            return Ok(false);
        }
        // Configuration may relocate the database, but its mere presence is
        // never evidence that this manager owns installed host packages.
        let database = host.command(pacman_conf, &["DBPath"], false)?;
        let local = format!("{}/local", database.trim().trim_end_matches('/'));
        Ok(root.directory(&local)?.is_some())
    }
    fn inventory(&self, root: &Root<'_>, host: &mut dyn Host) -> Result<Inventory> {
        let (database, packages) = pacman_dependencies(root, host, CLAIMS, false)?;
        Ok(Inventory {
            backend: Backend::Pacman,
            database,
            claims: packages
                .into_iter()
                .map(|p| Claim {
                    name: p.name,
                    version: p.version,
                    installed: p.installed,
                    held: p.held,
                })
                .collect(),
        })
    }
    fn dependencies(
        &self,
        root: &Root<'_>,
        host: &mut dyn Host,
        names: &[&str],
    ) -> Result<BTreeMap<String, Dependency>> {
        Ok(pacman_dependencies(root, host, names, true)?
            .1
            .into_iter()
            .map(|p| (p.name.clone(), p))
            .collect())
    }
    fn tool(&self) -> &'static str {
        package_paths::PACMAN.program("pacman")
    }
    fn arguments<'a>(
        &self,
        inventory: &'a Inventory,
        claims: &'a [String],
        simulate: bool,
    ) -> Vec<&'a str> {
        let mut args = vec!["-R", "--root", "/", "--dbpath", &inventory.database];
        if simulate {
            args.extend(["--print-format", "%n"]);
        } else {
            args.push("--noconfirm");
        }
        args.push("--");
        args.extend(claims.iter().map(String::as_str));
        args
    }
    fn targets(&self, text: &str) -> Result<Vec<String>> {
        text.lines()
            .map(|line| {
                ensure!(
                    !line.is_empty() && Backend::Pacman.valid_name(line),
                    "pacman could not describe a package removal"
                );
                Ok(line.to_owned())
            })
            .collect()
    }
    fn validate_targets(&self, targets: &[String], claims: &[String]) -> Result<()> {
        ensure!(targets.len() == claims.len() && targets.iter().collect::<BTreeSet<_>>() == claims.iter().collect::<BTreeSet<_>>(), "Pacman's removal plan did not name exactly the installed claims. Inspect sudo pacman -Dk or use --keep-packages.");
        Ok(())
    }
    fn hold_hint(&self, name: &str) -> String {
        format!("Review HoldPkg in /etc/pacman.conf, IgnorePkg, IgnoreGroup and included files. Release the rule protecting {name} yourself, or use --keep-packages.")
    }
    fn repair_hint(&self) -> &'static str {
        "sudo pacman -Dk and /var/log/pacman.log"
    }
    fn manager(&self) -> &'static str {
        "pacman"
    }
    fn removal_note(&self, name: &str) -> String {
        format!("Remove claim package {name} and its package record with pacman -R; retain configuration backups. Dependencies require the separate provenance and checks below.")
    }
    fn unused_hint(&self) -> &'static str {
        "Afterward review pacman -Qdtt, including optional dependencies. Remove only names your installation added and you no longer need; the list also includes unrelated packages. Without dependency provenance uninstall leaves dependencies. Review other proven-new pacman -Qqd names too; check pacman -R --print-format '%n' -- NAME selects only NAME and passes its dependency check. Remove alternate providers one at a time."
    }
    fn simulation_failure(&self, error: &anyhow::Error) -> String {
        let detail = format!("{error:#}");
        if detail.contains("breaks dependency") || detail.contains("could not satisfy dependencies")
        {
            format!("Removing the SeedDesk claims would break another package's dependency: {detail}. Change that package's dependency on the SeedDesk claims or use --keep-packages.")
        } else {
            format!("Could not simulate package claim removal: {detail}. Repair pacman (inspect {}) or use --keep-packages.", self.repair_hint())
        }
    }
}

struct DnfRemoval;

impl DnfRemoval {
    /// dnf's transaction headings for removals. Any other action heading means
    /// the solver would also install, upgrade or downgrade something.
    const REMOVALS: [&'static str; 3] = [
        "Removing:",
        "Removing dependent packages:",
        "Removing unused dependencies:",
    ];

    /// Installed packages by name with dnf's recorded reasons, and whether a
    /// versionlock entry or a main excludepkgs pattern protects each one.
    fn packages(&self, host: &mut dyn Host, names: &[&str]) -> Result<Vec<Dependency>> {
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let dnf = package_paths::DNF.program("dnf");
        let mut arguments = vec![
            "--quiet",
            "repoquery",
            "--installed",
            "--queryformat=%{name}\t%{evr}\t%{reason}\n",
        ];
        arguments.extend(names);
        let rows = host.command(dnf, &arguments, false)?;
        let holds = dnf_holds(&host.command(dnf, &["--quiet", "versionlock", "list"], false)?)?;
        let excludes = dnf_excludes(&host.command(dnf, &["--dump-main-config"], false)?);
        let mut observed = BTreeMap::new();
        for line in rows.lines().filter(|line| !line.is_empty()) {
            let fields: Vec<_> = line.split('\t').collect();
            ensure!(
                fields.len() == 3
                    && Backend::Dnf.valid_name(fields[0])
                    && Backend::Dnf.valid_version(fields[1]),
                "dnf returned an unrecognized installed package: {line:?}"
            );
            let (name, version, reason) = (fields[0], fields[1], fields[2]);
            if !names.contains(&name) {
                continue;
            }
            let held = holds
                .iter()
                .chain(&excludes)
                .try_fold(false, |held, pattern| {
                    Ok::<_, anyhow::Error>(held || hold_matches(pattern, name)?)
                })?;
            let dependency = Dependency {
                name: name.to_owned(),
                version: Some(version.to_owned()),
                installed: true,
                held,
                automatic: matches!(reason, "Dependency" | "Weak Dependency"),
            };
            // Multilib packages appear once per architecture; they must agree.
            if let Some(previous) = observed.insert(name.to_owned(), dependency) {
                ensure!(
                    observed[name] == previous,
                    "ambiguous multilib package {name}; retain dependencies"
                );
            }
        }
        Ok(observed.into_values().collect())
    }
}

/// `dnf versionlock list` prints a "Package name: PATTERN" line per entry.
fn dnf_holds(text: &str) -> Result<Vec<String>> {
    text.lines()
        .filter_map(|line| line.strip_prefix("Package name: "))
        .map(|pattern| {
            let pattern = pattern.split(" # ").next().unwrap_or(pattern).trim();
            ensure!(
                !pattern.is_empty() && !pattern.contains(char::is_whitespace),
                "dnf returned an unrecognized versionlock entry"
            );
            Ok(pattern.to_owned())
        })
        .collect()
}

/// `dnf --dump-main-config` prints `excludepkgs = a, b`; exclude is its alias.
fn dnf_excludes(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| line.split_once('='))
        .filter(|(key, _)| matches!(key.trim(), "excludepkgs" | "exclude"))
        .flat_map(|(_, value)| value.split([',', ' ']))
        .filter(|pattern| !pattern.is_empty())
        .map(str::to_owned)
        .collect()
}

impl NativeClaimRemoval for DnfRemoval {
    // Fedora's -devel packages require each other, freetype-devel and
    // harfbuzz-devel in a cycle; dnf removes such a set only together.
    fn removes_dependency_groups(&self) -> bool {
        true
    }
    fn commands(&self) -> Vec<&'static str> {
        vec![self.tool(), package_paths::DNF.program("rpm")]
    }
    fn environment(&self) -> &'static [(&'static str, &'static str)] {
        &[("PATH", "/usr/bin:/bin"), ("LC_ALL", "C")]
    }
    fn detected(&self, root: &Root<'_>, _host: &mut dyn Host) -> Result<bool> {
        Ok(Backend::Dnf.database().present_at(root.path))
    }
    fn inventory(&self, _root: &Root<'_>, host: &mut dyn Host) -> Result<Inventory> {
        Ok(Inventory {
            backend: Backend::Dnf,
            database: Backend::Dnf.database().path.to_owned(),
            claims: self
                .packages(host, CLAIMS)?
                .into_iter()
                .map(|package| Claim {
                    name: package.name,
                    version: package.version,
                    installed: package.installed,
                    held: package.held,
                })
                .collect(),
        })
    }
    fn dependencies(
        &self,
        _root: &Root<'_>,
        host: &mut dyn Host,
        names: &[&str],
    ) -> Result<BTreeMap<String, Dependency>> {
        Ok(self
            .packages(host, names)?
            .into_iter()
            .map(|package| (package.name.clone(), package))
            .collect())
    }
    fn tool(&self) -> &'static str {
        package_paths::DNF.program("dnf")
    }
    fn arguments<'a>(
        &self,
        _inventory: &'a Inventory,
        claims: &'a [String],
        simulate: bool,
    ) -> Vec<&'a str> {
        // dnf takes no "--"; validated package names never begin with "-".
        // A test transaction checks the plan without changing the system.
        let mut args = vec!["--assumeyes"];
        if simulate {
            args.push("--setopt=tsflags=test");
        }
        args.extend(["remove", "--no-autoremove"]);
        args.extend(claims.iter().map(String::as_str));
        args
    }
    fn targets(&self, text: &str) -> Result<Vec<String>> {
        let mut targets = Vec::new();
        let mut removing = None;
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed == "Nothing to do." {
                continue;
            }
            if trimmed == "Transaction Summary:" {
                break;
            }
            if !line.starts_with(char::is_whitespace) {
                if trimmed.ends_with(':') {
                    ensure!(
                        Self::REMOVALS.contains(&trimmed),
                        "dnf would change other packages while removing these: {trimmed}"
                    );
                    removing = Some(trimmed);
                }
                // The column heading precedes the first action.
                continue;
            }
            ensure!(
                removing.is_some(),
                "dnf could not describe a package removal"
            );
            let name = trimmed
                .split_whitespace()
                .next()
                .filter(|name| Backend::Dnf.valid_name(name))
                .context("dnf could not describe a package removal")?;
            targets.push(name.to_owned());
        }
        Ok(targets)
    }
    fn validate_targets(&self, targets: &[String], claims: &[String]) -> Result<()> {
        ensure!(targets.len() == claims.len() && targets.iter().collect::<BTreeSet<_>>() == claims.iter().collect::<BTreeSet<_>>(), "dnf's removal plan did not name exactly the installed claims. Inspect sudo dnf repoquery --installed seeddesk-host-install seeddesk-host-development or use --keep-packages.");
        Ok(())
    }
    fn hold_hint(&self, name: &str) -> String {
        format!("Review dnf versionlock list and excludepkgs in /etc/dnf/dnf.conf and its drop-ins. Release the entry protecting {name} yourself, or use --keep-packages.")
    }
    fn repair_hint(&self) -> &'static str {
        "sudo rpm --verifydb and sudo dnf history list"
    }
    fn manager(&self) -> &'static str {
        "dnf"
    }
    fn removal_note(&self, name: &str) -> String {
        format!("Remove claim package {name} and its package record with dnf remove --no-autoremove; dependencies require the separate provenance and checks below.")
    }
    fn unused_hint(&self) -> &'static str {
        "Afterward review dnf repoquery --unneeded against the installer log. Remove only names your installation added and you no longer need; the list also includes unrelated packages. Without dependency provenance uninstall leaves dependencies. Uninstall never runs dnf autoremove."
    }
    fn simulation_failure(&self, error: &anyhow::Error) -> String {
        let detail = format!("{error:#}");
        if detail.contains("would change other packages") {
            format!("{detail}. Change the package that depends on the SeedDesk claims or use --keep-packages.")
        } else {
            format!("Could not simulate package claim removal: {detail}. Repair dnf (inspect {}) or use --keep-packages.", self.repair_hint())
        }
    }
}

fn desc_values<'a>(text: &'a str, header: &str) -> Vec<&'a str> {
    let mut active = false;
    text.lines()
        .filter(|line| {
            if line.starts_with('%') && line.ends_with('%') {
                active = *line == header;
                false
            } else {
                active && !line.is_empty()
            }
        })
        .collect()
}

fn dpkg_claims(text: &str) -> Vec<Claim> {
    text.split("\n\n")
        .filter_map(|paragraph| {
            let field = |prefix| paragraph.lines().find_map(|line| line.strip_prefix(prefix));
            let name = field("Package: ")?;
            CLAIMS.contains(&name).then(|| Claim {
                name: name.to_owned(),
                version: field("Version: ").map(str::to_owned),
                installed: field("Status: ")
                    .is_some_and(|status| status.ends_with(" ok installed")),
                held: field("Status: ") == Some("hold ok installed"),
            })
        })
        .collect()
}

fn desc_value<'a>(text: &'a str, header: &str) -> Result<&'a str> {
    let mut values = Vec::new();
    let mut active = false;
    let mut found = false;
    for line in text.lines().filter(|line| !line.is_empty()) {
        if line.starts_with('%') && line.ends_with('%') {
            active = line == header;
            if active {
                ensure!(!found, "pacman claim metadata repeats {header}");
                found = true;
            }
        } else if active {
            values.push(line);
        }
    }
    ensure!(
        values.len() == 1,
        "pacman claim metadata must have one {header} value"
    );
    Ok(values[0])
}

fn hold_matches(pattern: &str, name: &str) -> Result<bool> {
    let pattern = CString::new(pattern)?;
    let name = CString::new(name)?;
    Ok(unsafe { libc::fnmatch(pattern.as_ptr(), name.as_ptr(), 0) } == 0)
}

fn pacman_dependencies(
    root: &Root<'_>,
    host: &mut dyn Host,
    selected: &[&str],
    require_reason: bool,
) -> Result<(String, Vec<Dependency>)> {
    let pacman_conf = package_paths::PACMAN.program("pacman-conf");
    let root_dir = host.command(pacman_conf, &["RootDir"], false)?;
    ensure!(
        root_dir.trim() == "/",
        "pacman's RootDir is not this host; review /etc/pacman.conf before retrying"
    );
    let database = host.command(pacman_conf, &["DBPath"], false)?;
    let database = database.trim().trim_end_matches('/').to_owned();
    ensure!(!database.is_empty(), "pacman-conf did not describe DBPath");
    root.at(&database)?;
    let holds = host.command(pacman_conf, &["HoldPkg"], false)?;
    let ignored = host.command(pacman_conf, &["IgnorePkg"], false)?;
    let ignored_groups = host.command(pacman_conf, &["IgnoreGroup"], false)?;
    let local = format!("{database}/local");
    ensure!(
        root.fence(&format!("{local}/desc"))? && root.directory(&local)?.is_some(),
        "pacman's local database is missing or unsafe; inspect sudo pacman -Dk before retrying"
    );
    let mut claims = Vec::new();
    let mut names = BTreeSet::new();
    for directory in root.children(&local)? {
        let leaf = Path::new(&directory)
            .file_name()
            .context("package record has no name")?
            .to_string_lossy();
        let suspect = selected
            .iter()
            .any(|name| leaf.starts_with(&format!("{name}-")));
        let metadata = fs::symlink_metadata(root.at(&directory)?)?;
        if !metadata.is_dir() {
            ensure!(
                !suspect,
                "pacman's claim record is not a directory at {directory}"
            );
            continue;
        }
        let desc = format!("{directory}/desc");
        // First identify the record with a bounded, non-following read.
        // Broken unrelated records cannot prevent uninstalling our claims.
        let preliminary = root
            .regular(&desc, CONFIG_LIMIT)
            .and_then(|bytes| bytes.context("missing record"))
            .and_then(|bytes| String::from_utf8(bytes).context("unreadable record"));
        let text = match preliminary {
            Ok(text) => text,
            Err(error) if suspect => {
                return Err(error).context("pacman's claim metadata is unusable")
            }
            Err(_) => continue,
        };
        let name = match desc_value(&text, "%NAME%") {
            Ok(name) => name,
            Err(error) if suspect => return Err(error),
            Err(_) => continue,
        };
        if !selected.contains(&name) {
            continue;
        }
        let protected = root
            .read_regular(&desc, CONFIG_LIMIT, true)?
            .context("pacman's claim metadata is missing")?;
        ensure!(
            protected == text.as_bytes(),
            "pacman's claim metadata changed during inspection"
        );
        ensure!(
            names.insert(name.to_owned()),
            "pacman's database has duplicate records for {name}"
        );
        let version = desc_value(&text, "%VERSION%")?;
        ensure!(
            Backend::Pacman.valid_version(version),
            "pacman's claim version is invalid"
        );
        let groups = desc_values(&text, "%GROUPS%");
        let held = holds
            .split_whitespace()
            .chain(ignored.split_whitespace())
            .try_fold(false, |held, pattern| {
                Ok::<_, anyhow::Error>(held || hold_matches(pattern, name)?)
            })?
            || ignored_groups
                .split_whitespace()
                .try_fold(false, |held, pattern| {
                    groups.iter().try_fold(held, |held, group| {
                        Ok::<_, anyhow::Error>(held || hold_matches(pattern, group)?)
                    })
                })?;
        claims.push(Dependency {
            name: name.to_owned(),
            version: Some(version.to_owned()),
            installed: true,
            held,
            automatic: if require_reason {
                let reason = desc_value(&text, "%REASON%")?;
                ensure!(
                    matches!(reason, "0" | "1"),
                    "pacman has an unknown installation reason"
                );
                reason == "1"
            } else {
                false
            },
        });
    }
    Ok((database, claims))
}
