//! Compiled host profiles and account-side native package probes.

use anyhow::{ensure, Context, Result};
use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

pub use crate::host_profile_source::{
    all_profiles, parse_profiles, Capability, Package, Requirements, Tier,
};
pub use crate::native_packages::{package_paths, Backend, PackageDatabase};
#[path = "host_profiles/backends.rs"]
mod backends;
pub use backends::{PackageUpdate, PackageUpdateSnapshot, UpdateScan};

const REQUIREMENTS: &str = include_str!("../../../config/host-requirements.json");

/// Explicit identity for checked child processes with the test identity guard.
/// Production builds ignore this variable.
pub const TEST_OS_RELEASE_ENV: &str = "SEEDDESK_TEST_OS_RELEASE";

/// Compatibility helper; native version grammars belong to their backend.
pub fn is_package_version(version: &str, backend: Backend) -> bool {
    backend.valid_version(version)
}

impl Requirements {
    pub fn install_hint(&self, needs: &[&str]) -> Result<String> {
        Ok(self.backend.install_command(&self.names_for_needs(needs)?))
    }

    pub fn reinstall_hint(&self, needs: &[&str]) -> Result<String> {
        Ok(self
            .backend
            .reinstall_command(&self.names_for_needs(needs)?))
    }

    pub fn verify_hint(&self, needs: &[&str]) -> Result<String> {
        Ok(self.backend.verify_command(&self.names_for_needs(needs)?))
    }
}

/// Select this machine's compiled profile through trusted system identity files.
pub fn current() -> Result<Requirements> {
    #[cfg(any(test, feature = "harness-clock"))]
    if let Some(profile) = harness::current() {
        return profile;
    }
    requirements_at(Path::new("/etc/os-release"))
}

#[cfg(any(test, debug_assertions, feature = "harness-clock"))]
fn require_fixture_identity(path: &Path) {
    if cfg!(test) || std::env::var_os("SEEDDESK_TEST_FIXTURE_IDENTITIES").is_some() {
        let resolved = path.canonicalize().unwrap_or_else(|_| path.to_owned());
        for host in ["/etc/os-release", "/usr/lib/os-release"] {
            let host = Path::new(host);
            assert!(
                path != host && resolved != host.canonicalize().unwrap_or_else(|_| host.to_owned()),
                "tests must inject an os-release identity with host_profiles::harness::with_os_release or profile_from_file; real host identity is forbidden"
            );
        }
    }
}

#[cfg(any(test, feature = "harness-clock"))]
pub mod harness {
    use super::*;
    use std::{cell::RefCell, path::PathBuf};

    thread_local! {
        static IDENTITY: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    }

    /// Discover this fixture's profile while `run` assembles and drives a window.
    /// No identity is taken from the real host, and other threads are unaffected.
    /// Use a fresh sealed test process for callers that cache their profile.
    pub fn with_os_release<T>(path: &Path, run: impl FnOnce() -> T) -> T {
        struct Restore(Option<PathBuf>);
        impl Drop for Restore {
            fn drop(&mut self) {
                IDENTITY.with(|identity| *identity.borrow_mut() = self.0.take());
            }
        }
        let _restore = Restore(IDENTITY.with(|identity| identity.replace(Some(path.to_owned()))));
        run()
    }

    pub(super) fn current() -> Option<Result<Requirements>> {
        IDENTITY.with(|identity| identity.borrow().as_deref().map(profile_from_file))
    }
}

/// Parse only the fields used for host selection, without shell evaluation.
pub fn parse_os_release(text: &str) -> Result<BTreeMap<String, String>> {
    let mut values = BTreeMap::new();
    for line in text.lines().map(str::trim) {
        let Some((key, raw)) = line.split_once('=') else {
            continue;
        };
        if !["ID", "ID_LIKE", "VERSION_ID", "UBUNTU_CODENAME"].contains(&key) {
            continue;
        }
        ensure!(!values.contains_key(key), "os-release declares {key} twice");
        let mut chars = raw.trim_start().chars().peekable();
        let mut value = String::new();
        let mut quote = None;
        let mut ended = false;
        while let Some(ch) = chars.next() {
            match ch {
                '#' if quote.is_none() => break,
                '\'' | '"' if !ended && quote.is_none() => quote = Some(ch),
                ch if quote == Some(ch) => quote = None,
                '\\' if quote != Some('\'') => {
                    let next = chars.next().context("invalid os-release escape")?;
                    if quote == Some('"') && !['$', '`', '"', '\\'].contains(&next) {
                        value.push('\\');
                    }
                    value.push(next);
                }
                ch if quote.is_none() && ch.is_whitespace() => ended = true,
                _ => {
                    ensure!(!ended, "os-release has an invalid {key}");
                    value.push(ch);
                }
            }
        }
        ensure!(quote.is_none(), "os-release has an invalid {key}");
        values.insert(key.to_owned(), value);
    }
    Ok(values)
}

/// Injectable trusted boundary. Only the fixed system path uses the standard
/// /usr/lib fallback; fixture paths never fall back to this machine's identity.
pub fn requirements_at(os_release: &Path) -> Result<Requirements> {
    requirements_at_for_build(os_release, cfg!(any(test, debug_assertions)))
}

fn requirements_at_for_build(os_release: &Path, checked: bool) -> Result<Requirements> {
    // An inherited fixture reaches worker threads as well as the child main
    // thread. Explicit fixture readers keep their own path; production keeps
    // its trusted system identity, regardless of inherited test variables.
    if checked
        && std::env::var_os("SEEDDESK_TEST_FIXTURE_IDENTITIES").is_some()
        && ["/etc/os-release", "/usr/lib/os-release"]
            .iter()
            .any(|path| os_release == Path::new(path))
    {
        if let Some(fixture) = std::env::var_os(TEST_OS_RELEASE_ENV) {
            return profile_from_file(Path::new(&fixture));
        }
    }
    #[cfg(any(test, debug_assertions, feature = "harness-clock"))]
    require_fixture_identity(os_release);
    let fallback =
        (os_release == Path::new("/etc/os-release")).then_some(Path::new("/usr/lib/os-release"));
    let resolved = identity_path_by(os_release, fallback, |path| {
        match std::fs::symlink_metadata(path) {
            Ok(_) => (),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let parent = path.parent().context("os-release has no parent")?;
        let parent_metadata = std::fs::symlink_metadata(parent)?;
        crate::system_executables::validate_stable_system_path_entry(
            parent,
            crate::system_executables::StablePathMetadata {
                uid: parent_metadata.uid(),
                mode: parent_metadata.mode(),
                is_symlink: parent_metadata.file_type().is_symlink(),
                is_file: parent_metadata.is_file(),
                is_directory: parent_metadata.is_dir(),
            },
            crate::system_executables::StableSystemEntryKind::Directory,
            "host distribution identity",
        )?;
        // A dangling or unsafe preferred entry is an error, never a fallback.
        let resolved = path
            .canonicalize()
            .context("resolve host distribution identity")?;
        crate::system_executables::verify_stable_system_regular_file(
            &resolved,
            "host distribution identity",
        )?;
        Ok(Some(resolved))
    })?;
    profile_from_file(&resolved)
}

fn identity_path_by(
    primary: &Path,
    fallback: Option<&Path>,
    probe: impl FnMut(&Path) -> Result<Option<std::path::PathBuf>>,
) -> Result<std::path::PathBuf> {
    let paths = std::iter::once(primary)
        .chain(fallback)
        .map(|path| path.to_str().context("os-release path is not UTF-8"))
        .collect::<Result<Vec<_>>>()?;
    crate::system_executables::first_verified_path(&paths, probe)
        .context("cannot recognise host distribution from the known os-release files")
}

/// File fixtures use the production ordered selector and profile parser,
/// while production uses requirements_at to verify root ownership as well.
pub fn profile_from_files(primary: &Path, fallback: Option<&Path>) -> Result<Requirements> {
    let path = identity_path_by(primary, fallback, |path| {
        match std::fs::symlink_metadata(path) {
            Ok(_) => Ok(Some(path.to_owned())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    })?;
    profile_from_file(&path)
}

pub fn profile_from_file(os_release: &Path) -> Result<Requirements> {
    #[cfg(any(test, debug_assertions, feature = "harness-clock"))]
    require_fixture_identity(os_release);
    let text =
        std::fs::read_to_string(os_release).context("read host distribution from os-release")?;
    parse_profiles(REQUIREMENTS, &parse_os_release(&text)?)
}

pub fn missing<'a>(
    packages: &'a [Package],
    development: bool,
    installed: &BTreeSet<String>,
) -> Vec<&'a Package> {
    packages
        .iter()
        .filter(|p| development || p.tier == Tier::Install)
        .filter(|p| !p.satisfied(installed))
        .collect()
}

pub fn installed(packages: &[Package], backend: Backend) -> Result<BTreeSet<String>> {
    let names: BTreeSet<_> = packages
        .iter()
        .filter(|p| p.gap.is_none() && p.not_applicable.is_none())
        .flat_map(|p| std::iter::once(&p.name).chain(&p.alternatives))
        .collect();
    if names.is_empty() {
        return Ok(BTreeSet::new());
    }
    let dependencies: Vec<_> = packages
        .iter()
        .filter(|p| p.gap.is_none() && p.not_applicable.is_none())
        .flat_map(|p| {
            std::iter::once(&p.name)
                .chain(&p.alternatives)
                .map(move |name| (name.as_str(), p.minimum_version.as_deref()))
        })
        .collect();
    backend.satisfied_dependencies(&dependencies)
}

fn needed_dependencies(packages: &[Package], development: bool) -> Vec<(&str, Option<&str>)> {
    packages
        .iter()
        .filter(|p| development || p.tier == Tier::Install)
        .filter(|p| p.gap.is_none() && p.not_applicable.is_none())
        .flat_map(|p| {
            std::iter::once(&p.name)
                .chain(&p.alternatives)
                .map(move |name| (name.as_str(), p.minimum_version.as_deref()))
        })
        .collect()
}

pub fn release_notice(requirements: &Requirements) -> String {
    format!(
        "SeedDesk has not been validated on this release ({}) yet. Every package it needs is available from this machine's package sources, so it continues. Acceptance gates, including the one make run runs, need a validated release; use make run-fast here.",
        requirements.id
    )
}

pub fn unavailable_finding(requirements: &Requirements, unoffered: &[&Package]) -> String {
    let mut lines = vec![format!(
        "SeedDesk has not been validated on this release ({}) yet, and this machine's package sources do not offer everything it needs:",
        requirements.id
    )];
    for package in unoffered {
        if let Some(gap) = &package.gap {
            lines.push(format!("  {}: {gap}", package.need_id));
            continue;
        }
        let names: Vec<_> = std::iter::once(package.name.as_str())
            .chain(package.alternatives.iter().map(String::as_str))
            .collect();
        let minimum = package
            .minimum_version
            .as_ref()
            .map(|v| format!(" (>= {v})"))
            .unwrap_or_default();
        lines.push(format!(
            "  {}: {}{minimum}, for {}",
            package.need_id,
            names.join(" or "),
            package.purpose
        ));
    }
    lines.push(requirements.backend.repository_refresh_advice().to_owned());
    lines.push("If they are still missing, this release needs its own package names in config/host-requirements.json; see docs/agents/reference/HOST_DISTRIBUTIONS.md.".to_owned());
    lines.join("\n")
}

fn release_outcome(
    requirements: &Requirements,
    development: bool,
    offered: &BTreeSet<String>,
) -> Result<Option<String>> {
    let unoffered = missing(&requirements.packages, development, offered);
    ensure!(
        unoffered.is_empty(),
        "{}",
        unavailable_finding(requirements, &unoffered)
    );
    Ok(Some(release_notice(requirements)))
}

/// Returns None if validated; otherwise queries release repos read-only without sudo (returning
/// notice or missing-package refusal). cache directs dnf to SeedDesk's own subdir instead of
/// creating an account cache.
pub fn unvalidated_release(
    requirements: &Requirements,
    development: bool,
    cache: Option<&Path>,
) -> Result<Option<String>> {
    if requirements.validated {
        return Ok(None);
    }
    let offered = requirements.backend.available_dependencies(
        &needed_dependencies(&requirements.packages, development),
        cache,
    )?;
    release_outcome(requirements, development, &offered)
}

pub fn unvalidated_release_by(
    requirements: &Requirements,
    development: bool,
    run: impl FnMut(&str, &[&str]) -> Result<(Option<i32>, String, String)>,
) -> Result<Option<String>> {
    if requirements.validated {
        return Ok(None);
    }
    let offered = requirements.backend.available_dependencies_by(
        &needed_dependencies(&requirements.packages, development),
        run,
    )?;
    release_outcome(requirements, development, &offered)
}

pub fn finding(missing: &[&Package], backend: Backend, profile: &str) -> Option<String> {
    if missing.is_empty() {
        return None;
    }
    let gaps: Vec<_> = missing
        .iter()
        .filter_map(|p| p.gap.as_ref().map(|reason| format!("{}: {reason}", p.name)))
        .collect();
    if !gaps.is_empty() {
        return Some(format!(
            "host profile {profile} has unresolved needs: {}. See docs/agents/reference/HOST_DISTRIBUTIONS.md",
            gaps.join("; ")
        ));
    }
    let mut grouped: Vec<(&Package, Vec<&str>)> = Vec::new();
    for package in missing {
        if let Some((_, purposes)) = grouped.iter_mut().find(|(p, _)| p.name == package.name) {
            if !purposes.contains(&package.purpose.as_str()) {
                purposes.push(&package.purpose);
            }
        } else {
            grouped.push((package, vec![&package.purpose]));
        }
    }
    let names: Vec<_> = grouped.iter().map(|(p, _)| p.name.as_str()).collect();
    let reasons = grouped
        .iter()
        .map(|(p, purposes)| {
            let minimum = missing
                .iter()
                .filter(|item| item.name == p.name)
                .find_map(|item| item.minimum_version.as_ref());
            format!(
                "{}{} ({})",
                p.name,
                minimum.map(|v| format!(" >= {v}")).unwrap_or_default(),
                purposes.join("; ")
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    let repair = backend.repair_hint(&names);
    Some(format!(
        "this machine is missing packages SeedDesk needs: {reasons}. Repair: {repair}. Verify: {}",
        backend.verify_command(&names)
    ))
}

#[cfg(test)]
mod identity_guard_tests {
    fn process_fixture() -> tempfile::NamedTempFile {
        use std::io::Write;
        let mut fixture = tempfile::NamedTempFile::new().unwrap();
        fixture.write_all(b"ID=ubuntu\nVERSION_ID=24.04\n").unwrap();
        std::env::set_var("SEEDDESK_TEST_FIXTURE_IDENTITIES", "1");
        std::env::set_var(super::TEST_OS_RELEASE_ENV, fixture.path());
        fixture
    }

    fn assert_identity_refusal(run: impl FnOnce() + std::panic::UnwindSafe) {
        let panic = std::panic::catch_unwind(run).expect_err("real host identity was accepted");
        let message = panic
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| panic.downcast_ref::<&str>().copied())
            .expect("identity refusal must explain why");
        assert!(message.contains("tests must inject an os-release identity"));
    }

    #[test]
    fn checked_process_fixture_reaches_background_threads() {
        seeddesk_test_seal::seal_test!();
        let fixture = process_fixture();
        let expected = super::profile_from_file(fixture.path()).unwrap().id;
        let selected = std::thread::spawn(super::current).join().unwrap().unwrap();
        assert_eq!(selected.id, expected);
    }

    #[test]
    fn production_selection_ignores_inherited_process_fixture() {
        seeddesk_test_seal::seal_test!();
        let _fixture = process_fixture();
        // Exercise the production selection branch under the strict reader:
        // it must refuse the implicit host path instead of using the fixture.
        assert_identity_refusal(|| {
            let _ =
                super::requirements_at_for_build(std::path::Path::new("/etc/os-release"), false);
        });
    }

    #[test]
    fn checked_process_fixture_cannot_name_the_real_host_identity() {
        seeddesk_test_seal::seal_test!();
        std::env::set_var("SEEDDESK_TEST_FIXTURE_IDENTITIES", "1");
        std::env::set_var(super::TEST_OS_RELEASE_ENV, "/etc/os-release");
        assert_identity_refusal(|| {
            let _ = super::current();
        });
    }

    #[test]
    #[should_panic(expected = "tests must inject an os-release identity")]
    fn current_refuses_implicit_host_identity() {
        let _ = super::current();
    }

    #[test]
    #[should_panic(expected = "tests must inject an os-release identity")]
    fn repair_refuses_implicit_host_identity() {
        let _ = crate::host_repairs::repair(&["private-session-bus"], false);
    }

    #[test]
    fn current_accepts_a_scoped_identity_fixture() {
        use std::io::Write;
        let mut fixture = tempfile::NamedTempFile::new().unwrap();
        fixture.write_all(b"ID=ubuntu\nVERSION_ID=24.04\n").unwrap();
        super::harness::with_os_release(fixture.path(), || {
            assert!(super::current().is_ok());
        });
    }
}
