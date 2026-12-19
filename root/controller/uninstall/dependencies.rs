//! Only before/after installation provenance can authorize dependency cleanup.
use super::{
    packages::{self, ClaimRemoval},
    providers, Host, Root,
};
use crate::native_packages::Backend;
use anyhow::{bail, ensure, Context, Result};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    os::unix::fs::MetadataExt,
};

pub(super) const RECORD: &str = "/var/lib/seeddesk/host-dependency-packages-v1.json";

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Record {
    version: u32,
    backend: String,
    #[serde(deserialize_with = "unique_packages")]
    pub(super) packages: BTreeMap<String, String>,
}

pub(super) fn read(root: &Root<'_>, backend: Backend) -> Result<Option<Record>> {
    let Some(bytes) = root.read_regular(RECORD, 1024 * 1024, true)? else {
        return Ok(None);
    };
    ensure!(
        std::fs::symlink_metadata(root.at(RECORD)?)?.mode() & 0o077 == 0,
        "dependency provenance is not private"
    );
    let record: Record = serde_json::from_slice(&bytes)
        .context("dependency provenance is damaged or unsupported")?;
    ensure!(
        record.version == 1
            && serde_json::from_value::<Backend>(serde_json::Value::String(
                record.backend.clone()
            ))? == backend
            && record.packages.len() <= 16384,
        "dependency provenance is damaged, unsupported or for another backend"
    );
    for (name, version) in &record.packages {
        ensure!(
            backend.valid_name(name)
                && !name.starts_with("seeddesk-host-")
                && backend.valid_version(version),
            "dependency provenance has an invalid package"
        );
    }
    Ok(Some(record))
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Decision {
    pub(super) name: String,
    pub(super) version: String,
    pub(super) remove: bool,
    pub(super) reason: String,
}
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Plan {
    pub(super) record: Option<Record>,
    pub(super) decisions: Vec<Decision>,
    pub(super) order: Vec<String>,
    pub(super) notice: Option<String>,
}

pub(super) fn plan(
    root: &Root<'_>,
    inventory: &packages::Inventory,
    claims: &[String],
    restoration: Option<(&providers::Replacement, &str)>,
    host: &mut impl Host,
) -> Plan {
    let mut plan = Plan::default();
    match read(root, inventory.backend) {
        Ok(Some(record)) => plan.record = Some(record),
        result => {
            let detail = match result {
                Err(error) => format!("{error:#}"),
                _ => "no dependency provenance was recorded".to_owned(),
            };
            plan.notice = Some(format!(
                "Keep unrecorded dependencies: {detail}. {}",
                inventory.backend.unused_hint()
            ));
            return plan;
        }
    }
    let record = plan.record.as_ref().unwrap();
    let observation = inventory.backend.claim_removal().dependencies(
        root,
        host,
        record
            .packages
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .as_slice(),
    );
    for (name, version) in &record.packages {
        let reason = match &observation {
            Err(error) => Some(format!("could not inspect package state safely: {error:#}")),
            Ok(packages) => eligibility(packages.get(name), version),
        };
        plan.decisions.push(Decision {
            name: name.clone(),
            version: version.clone(),
            remove: false,
            reason: reason.unwrap_or_else(|| {
                "removal would break a dependency or select another package".to_owned()
            }),
        });
    }
    if let Ok(observed) = observation {
        let mut selected = claims.to_vec();
        let mut grouped = BTreeMap::new();
        let mut pending: BTreeSet<String> = plan
            .decisions
            .iter()
            .map(|decision| decision.name.clone())
            .collect();
        loop {
            let mut progress = false;
            for decision in &mut plan.decisions {
                if decision.remove
                    || grouped.contains_key(&decision.name)
                    || eligibility(observed.get(&decision.name), &decision.version).is_some()
                {
                    continue;
                }
                let mut targets = selected.clone();
                targets.push(decision.name.clone());
                let simulation = if let Some((replacement, text)) = restoration {
                    ensure_dpkg_restoration(inventory.backend).and_then(|()| {
                        replacement
                            .simulate_dependency_removal(host, &targets, text)
                            .map(|()| Vec::new())
                    })
                } else {
                    simulate(inventory, &targets, host).and_then(|extra| {
                        removable_group(&extra, &pending, &observed, record).map(|()| extra)
                    })
                };
                match simulation {
                    Ok(extra) => {
                        selected = targets;
                        selected.extend(extra.iter().cloned());
                        plan.order.push(decision.name.clone());
                        plan.order.extend(extra.iter().cloned());
                        decision.remove = true;
                        decision.reason = "newly installed by SeedDesk, unchanged and automatic; native dependency check permits removal".to_owned();
                        pending.remove(&decision.name);
                        for name in &extra {
                            pending.remove(name);
                        }
                        grouped.extend(extra.into_iter().map(|name| (name, decision.name.clone())));
                        progress = true;
                    }
                    Err(error) => {
                        decision.reason = format!(
                            "native dependency check does not permit this removal: {error:#}"
                        )
                    }
                }
            }
            for decision in &mut plan.decisions {
                if let Some(with) = grouped.remove(&decision.name) {
                    decision.remove = true;
                    decision.reason = format!("newly installed by SeedDesk, unchanged and automatic; native dependency check permits removing it together with {with}, which cannot be removed without it");
                }
            }
            if !progress {
                break;
            }
        }
    }
    plan
}

/// Extra solver targets are removable only as recorded dependencies still
/// pending removal, each unchanged, automatic and unheld on its own.
fn removable_group(
    extra: &[String],
    pending: &BTreeSet<String>,
    observed: &BTreeMap<String, packages::Dependency>,
    record: &Record,
) -> Result<()> {
    for name in extra {
        let reason = if !pending.contains(name) {
            Some("not a recorded dependency awaiting removal".to_owned())
        } else {
            eligibility(observed.get(name), &record.packages[name])
        };
        if let Some(reason) = reason {
            bail!("native solver also selected {name}, which stays: {reason}");
        }
    }
    Ok(())
}

fn ensure_dpkg_restoration(backend: Backend) -> Result<()> {
    ensure!(
        backend == Backend::Dpkg,
        "crash-handler restoration cannot describe this package database"
    );
    Ok(())
}

fn eligibility(package: Option<&packages::Dependency>, version: &str) -> Option<String> {
    let Some(package) = package else {
        return Some("already absent".to_owned());
    };
    if !package.installed {
        Some("not fully installed".to_owned())
    } else if package.version.as_deref() != Some(version) {
        Some("version changed since SeedDesk installed it".to_owned())
    } else if !package.automatic {
        Some("marked manual or explicit; keep the person's choice".to_owned())
    } else if package.held {
        Some("held; uninstall never overrides holds".to_owned())
    } else {
        None
    }
}

/// The solver's removal targets, which include every reviewed name. Extra
/// targets are returned for the caller to judge; a backend removing no groups
/// accepts none.
fn simulate(
    inventory: &packages::Inventory,
    selected: &[String],
    host: &mut impl Host,
) -> Result<Vec<String>> {
    let backend = inventory.backend;
    let text = host.command(
        backend.removal_tool(),
        &backend.removal_arguments(inventory, selected, true),
        false,
    )?;
    // A removal must not install a replacement provider or broaden its targets.
    if let Some(installation) = text.lines().find(|line| line.starts_with("Inst ")) {
        bail!("native solver would install another package: {installation}");
    }
    let targets = backend.removal_targets(&text)?;
    let reported = targets.iter().collect::<BTreeSet<_>>();
    let reviewed = selected.iter().collect::<BTreeSet<_>>();
    let extra = reported
        .difference(&reviewed)
        .map(|name| name.as_str())
        .collect::<Vec<_>>();
    let omitted = reviewed
        .difference(&reported)
        .map(|name| name.as_str())
        .collect::<Vec<_>>();
    // Name the difference, so a kept dependency says what the solver wanted.
    let names = |names: &[&str]| match names.is_empty() {
        true => "none".to_owned(),
        false => names.join(", "),
    };
    ensure!(
        targets.len() == reported.len()
            && omitted.is_empty()
            && (extra.is_empty() || backend.claim_removal().removes_dependency_groups()),
        "native solver selected packages outside the reviewed names, or omitted a target (also selected: {}; omitted: {})",
        names(&extra),
        names(&omitted)
    );
    Ok(extra.into_iter().map(str::to_owned).collect())
}

pub(super) fn apply(
    root: &Root<'_>,
    inventory: &packages::Inventory,
    plan: &Plan,
    host: &mut impl Host,
    completed: &mut Vec<String>,
) -> Result<()> {
    if plan.order.is_empty() {
        return Ok(());
    }
    ensure!(
        read(root, inventory.backend)? == plan.record,
        "dependency provenance changed; dependencies were kept"
    );
    let mut removed = false;
    let record = plan.record.as_ref().unwrap();
    let mut done = BTreeSet::new();
    let result = (|| -> Result<()> {
        for (index, name) in plan.order.iter().enumerate() {
            if done.contains(name) {
                continue;
            }
            let version = &record.packages[name];
            let observed =
                inventory
                    .backend
                    .claim_removal()
                    .dependencies(root, host, &[name.as_str()])?;
            if let Some(reason) = eligibility(observed.get(name), version) {
                completed.push(format!("Kept dependency {name}: {reason}"));
                continue;
            }
            let mut selected = vec![name.clone()];
            // Recheck after each removal: alternate providers may each be removable
            // alone, but the remaining provider may now be required. A group
            // may take only later planned names, each still eligible itself.
            let later: BTreeSet<String> = plan.order[index + 1..]
                .iter()
                .filter(|later| !done.contains(*later))
                .cloned()
                .collect();
            let group = simulate(inventory, &selected, host).and_then(|extra| {
                let names = extra.iter().map(String::as_str).collect::<Vec<_>>();
                let current = match names.is_empty() {
                    true => BTreeMap::new(),
                    false => inventory
                        .backend
                        .claim_removal()
                        .dependencies(root, host, &names)?,
                };
                removable_group(&extra, &later, &current, record).map(|()| extra)
            });
            match group {
                Ok(extra) => selected.extend(extra),
                Err(error) => {
                    completed.push(format!("Kept dependency {name}: {error:#}"));
                    continue;
                }
            }
            // The guard hook calls back into the controller running this
            // uninstall: the maintenance controller in account mode.
            let controller = host.controller()?;
            let args = inventory
                .backend
                .claim_removal()
                .dependency_arguments(inventory, &selected, controller);
            host.command(
                inventory.backend.removal_tool(),
                &args.iter().map(String::as_str).collect::<Vec<_>>(),
                true,
            )?;
            removed = true;
            for name in selected {
                completed.push(format!("Removed dependency package {name}"));
                done.insert(name);
            }
        }
        Ok(())
    })();
    // Development packages can remove linker names without triggering libc's
    // cache update. Refresh once after the final successful removal, including
    // when a later removal failed and uninstall needs to be retried.
    if removed {
        host.command(linker_cache_tool(inventory.backend), &[], true)
            .context("refresh the linker cache after dependency removal")?;
        completed.push("Refreshed the linker cache after removing dependency packages".to_owned());
    }
    result
}

pub(super) fn linker_cache_tool(backend: Backend) -> &'static str {
    match backend {
        Backend::Dpkg => "/usr/sbin/ldconfig",
        Backend::Pacman | Backend::Dnf => "/usr/bin/ldconfig",
    }
}

pub(super) fn guard_no_install(text: &str) -> Result<()> {
    let mut lines = text.lines();
    lines
        .by_ref()
        .take_while(|line| !line.is_empty())
        .for_each(|_| {});
    for line in lines {
        ensure!(
            !line
                .split_whitespace()
                .last()
                .is_some_and(|action| action.starts_with('/')),
            "APT would install a package during dependency removal; keep the dependency"
        );
    }
    Ok(())
}

fn unique_packages<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<BTreeMap<String, String>, D::Error> {
    struct Unique;
    impl<'de> serde::de::Visitor<'de> for Unique {
        type Value = BTreeMap<String, String>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("unique dependency names and versions")
        }
        fn visit_map<M: serde::de::MapAccess<'de>>(
            self,
            mut map: M,
        ) -> std::result::Result<Self::Value, M::Error> {
            let mut packages = BTreeMap::new();
            while let Some((name, version)) = map.next_entry::<String, String>()? {
                if packages.insert(name, version).is_some() {
                    return Err(serde::de::Error::custom("duplicate dependency name"));
                }
            }
            Ok(packages)
        }
    }
    deserializer.deserialize_map(Unique)
}
