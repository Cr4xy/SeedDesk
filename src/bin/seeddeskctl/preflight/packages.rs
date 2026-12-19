//! Controller adapters for the shared host profile layer.

pub(crate) use seeddesk::host_profiles::*;

#[cfg(test)]
use anyhow::{ensure, Result};
#[cfg(test)]
use serde::Deserialize;
#[cfg(test)]
const REQUIREMENTS: &str = include_str!("../../../../config/host-requirements.json");

#[cfg(test)]
pub(crate) fn requirements() -> Result<Vec<Package>> {
    let os = parse_os_release("ID=ubuntu\nVERSION_ID=24.04\n")?;
    Ok(parse_profiles(REQUIREMENTS, &os)?.packages)
}

#[cfg(test)]
pub(crate) fn parse(text: &str) -> Result<Vec<Package>> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Legacy {
        schema: u32,
        packages: Vec<Package>,
    }
    let document: Legacy = serde_json::from_str(text)?;
    ensure!(
        document.schema == 1 && !document.packages.is_empty(),
        "invalid legacy requirements"
    );
    for package in &document.packages {
        ensure!(
            !package.purpose.trim().is_empty(),
            "a package must say what it is for"
        );
        for name in std::iter::once(&package.name).chain(&package.alternatives) {
            ensure!(
                Backend::Dpkg.valid_name(name),
                "invalid Debian package name"
            );
        }
        if let Some(minimum) = &package.minimum_version {
            ensure!(
                is_package_version(minimum, Backend::Dpkg),
                "invalid Debian version"
            );
        }
    }
    Ok(document.packages)
}

#[cfg(test)]
pub(crate) fn missing_packages_finding(missing: &[&Package]) -> Option<String> {
    finding(missing, Backend::Dpkg, "ubuntu-24.04")
}
