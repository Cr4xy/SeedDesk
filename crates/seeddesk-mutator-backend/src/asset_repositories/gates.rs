//! The configured clones as SeedDesk's own gates see them.
//!
//! The canonical checkout's `make check`, the flake hunt and the Release
//! Gate's checks test every
//! configured repository's clone at its checked-out commit, as both its
//! checkout and its base (`seeddesk_asset_repositories::host_input`), so a
//! SeedDesk change to a shared crate runs the jobs of every repository app
//! that uses it. None is started by a program that knows the person's
//! configuration, so the Mutator writes the list for each: `make check` asks
//! the repository's command-line copy of this executable
//! ([`HOST_INPUT_ARGUMENT`]), the hunt reads a file the Mutator keeps in its
//! home ([`refresh_hunt_host_input`]), and a check reads one written as it
//! starts ([`write_held_host_input`]). Each named clone is held for as
//! long as the gate runs, and a clone that cannot stand for a commit is left
//! out and said so: it never fails a SeedDesk gate.

use crate::asset_repository_locations;
use anyhow::{bail, Context, Result};
use seeddesk_asset_repositories::{
    holds::{self, Binding, HoldKind},
    host_input, HostInput, RepositoryName,
};
use std::path::Path;

/// `mutator-cli --seeddesk-app-repositories-host-input OUTPUT`: what a
/// canonical checkout's `make check` runs before its gate.
pub const HOST_INPUT_ARGUMENT: &str = "--seeddesk-app-repositories-host-input";

/// Write configured clones to `OUTPUT`, held until the calling canonical `make check` exits, and
/// print each skipped repo; omit the file when empty so the gate sees SeedDesk alone.
pub fn run_host_input_cli(arguments: &[String]) -> Result<()> {
    let [output] = arguments else {
        bail!("usage: {HOST_INPUT_ARGUMENT} OUTPUT");
    };
    let output = Path::new(output);
    if !output.is_absolute() {
        bail!("{HOST_INPUT_ARGUMENT} writes to an absolute path, not {output:?}");
    }
    let Some(locations) = asset_repository_locations() else {
        return Ok(());
    };
    let mut clones = host_input::configured_clones(&locations);
    let caller = std::os::unix::process::parent_id();
    clones.hold(
        &locations,
        &format!("canonical-check-{caller}"),
        Binding::Process(caller),
        crate::now_unix_ms(),
    );
    for note in clones.notes() {
        println!("{note}");
    }
    if clones.repositories.is_empty() {
        return Ok(());
    }
    clones.host_input()?.write(output).with_context(|| {
        format!(
            "write the asset repositories' host input to {}",
            output.display()
        )
    })
}

/// Write configured clones to `path` (always creating the file, empty if none) for Release Gate
/// checks, held under `holder*` for `supervisor` while running; return skipped repo names.
pub fn write_held_host_input(
    path: &Path,
    holder: &str,
    supervisor: Option<u32>,
) -> Result<Vec<String>> {
    let Some(locations) = asset_repository_locations() else {
        HostInput::default()
            .write(path)
            .with_context(|| format!("write the host input {}", path.display()))?;
        return Ok(Vec::new());
    };
    let mut clones = host_input::configured_clones(&locations);
    if let Some(supervisor) = supervisor {
        clones.hold(
            &locations,
            &format!("{holder}-{supervisor}"),
            Binding::Process(supervisor),
            crate::now_unix_ms(),
        );
    }
    clones
        .host_input()?
        .write(path)
        .with_context(|| format!("write the host input {}", path.display()))?;
    Ok(clones.notes())
}

pub fn hunt_host_input(home: &Path) -> std::path::PathBuf {
    home.join("app-repositories.json")
}

/// Rewrite the flake hunt's host input with current clones held for `supervisor`, returning skipped
/// repo names; always write the file (even empty) because the hunt reads it every pass.
pub fn refresh_hunt_host_input(home: &Path, supervisor: Option<u32>) -> Result<Vec<String>> {
    let path = hunt_host_input(home);
    let Some(locations) = asset_repository_locations() else {
        HostInput::default()
            .write(&path)
            .with_context(|| format!("write the flake hunt's host input {}", path.display()))?;
        return Ok(Vec::new());
    };
    let mut clones = host_input::configured_clones(&locations);
    if let Some(supervisor) = supervisor {
        let holder = format!("flake-hunt-{supervisor}");
        clones.hold(
            &locations,
            &holder,
            Binding::Process(supervisor),
            crate::now_unix_ms(),
        );
        // A clone the hunt no longer names is the hunt's no longer: its
        // runs that read it end inconclusive, and nothing keeps it for them.
        let named = clones
            .repositories
            .iter()
            .map(|repository| repository.name.clone())
            .collect::<Vec<_>>();
        for entry in std::fs::read_dir(locations.store())
            .into_iter()
            .flatten()
            .flatten()
        {
            let Some(name) = entry
                .file_name()
                .to_str()
                .and_then(|name| RepositoryName::parse(name).ok())
            else {
                continue;
            };
            if !named.contains(&name) {
                let _ = holds::release(&locations, &name, HoldKind::Gate, &holder);
            }
        }
    }
    clones
        .host_input()?
        .write(&path)
        .with_context(|| format!("write the flake hunt's host input {}", path.display()))?;
    Ok(clones.notes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_asset_repositories::{
        configuration::{self, Configuration, RepositoryEntry, RepositoryTrust},
        Locations,
    };
    use std::process::Command;

    fn git(directory: &Path, arguments: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(directory)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
            ])
            .args(arguments)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn configured() -> (Locations, std::path::PathBuf, String) {
        let locations = asset_repository_locations().expect("a sealed test has a home of its own");
        let entry = |name: &str| RepositoryEntry {
            name: RepositoryName::parse(name).unwrap(),
            url: format!("https://example.invalid/{name}.git"),
            branch: None,
            trust: RepositoryTrust::CoDev,
            approved_commit: None,
        };
        std::fs::create_dir_all(locations.configuration_directory()).unwrap();
        seeddesk_atomic_file::write(
            locations.configuration(),
            configuration::render(&Configuration {
                repositories: vec![entry("our-apps"), entry("not-cloned")],
            }),
        )
        .unwrap();
        let clone = locations.clone_directory(&RepositoryName::parse("our-apps").unwrap());
        std::fs::create_dir_all(&clone).unwrap();
        git(&clone, &["init", "-q", "-b", "main"]);
        git(&clone, &["commit", "-q", "--allow-empty", "-m", "apps"]);
        let commit = git(&clone, &["rev-parse", "HEAD"]);
        (locations, clone, commit)
    }

    #[test]
    fn the_hunt_reads_every_clone_at_its_commit_held_while_its_supervisor_runs() {
        seeddesk_test_seal::seal_test!();
        let (locations, clone, commit) = configured();
        let home = tempfile::tempdir().unwrap();
        let supervisor = std::process::id();
        let notes = refresh_hunt_host_input(home.path(), Some(supervisor)).unwrap();
        assert_eq!(
            notes,
            ["The asset repository not-cloned has no clone yet, so this gate leaves it out."]
        );
        let input =
            HostInput::parse(&std::fs::read(hunt_host_input(home.path())).unwrap()).unwrap();
        assert_eq!(input.repositories.len(), 1);
        assert_eq!(input.repositories[0].checkout, clone);
        assert_eq!(input.repositories[0].base.as_deref(), Some(commit.as_str()));
        let name = RepositoryName::parse("our-apps").unwrap();
        let held = holds::holds(&locations, &name).unwrap();
        let record = held[0].record.as_ref().unwrap();
        assert_eq!(record.kind, HoldKind::Gate);
        assert_eq!(record.process.unwrap().pid, supervisor);
        assert!(held[0].live());
    }

    #[test]
    fn a_release_check_names_every_clone_first_and_holds_them_once_its_supervisor_runs() {
        seeddesk_test_seal::seal_test!();
        let directory = tempfile::tempdir().unwrap();
        let output = directory.path().join("app-repositories-all-tests.json");
        assert!(write_held_host_input(&output, "release-check", None)
            .unwrap()
            .is_empty());
        assert!(HostInput::parse(&std::fs::read(&output).unwrap())
            .unwrap()
            .repositories
            .is_empty());
        let (locations, clone, _) = configured();
        write_held_host_input(&output, "release-check", None).unwrap();
        let name = RepositoryName::parse("our-apps").unwrap();
        assert!(holds::holds(&locations, &name).unwrap().is_empty());
        let supervisor = std::process::id();
        write_held_host_input(&output, "release-check", Some(supervisor)).unwrap();
        let input = HostInput::parse(&std::fs::read(&output).unwrap()).unwrap();
        assert_eq!(input.repositories[0].checkout, clone);
        let held = holds::holds(&locations, &name).unwrap();
        assert_eq!(
            held[0].record.as_ref().unwrap().process.unwrap().pid,
            supervisor
        );
        assert!(held[0].live());
    }

    #[test]
    fn the_canonical_check_is_handed_the_clones_and_nothing_without_any() {
        seeddesk_test_seal::seal_test!();
        let directory = tempfile::tempdir().unwrap();
        let output = directory.path().join("app-repositories.json");
        run_host_input_cli(&[output.to_string_lossy().into_owned()]).unwrap();
        assert!(
            !output.exists(),
            "nothing is configured, so nothing is named"
        );
        let (_, clone, _) = configured();
        run_host_input_cli(&[output.to_string_lossy().into_owned()]).unwrap();
        let input = HostInput::parse(&std::fs::read(&output).unwrap()).unwrap();
        assert_eq!(input.repositories[0].checkout, clone);
        assert!(run_host_input_cli(&["relative.json".to_owned()]).is_err());
        assert!(run_host_input_cli(&[]).is_err());
    }
}
