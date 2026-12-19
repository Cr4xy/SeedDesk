//! The list of asset repositories a trusted host hands SeedDesk's build tools.
//!
//! The tools never learn which repositories exist from the tree. Whoever runs
//! them for a person — a chat's build broker, the merge manager, the installer
//! — writes one small file naming each repository's name, the checkout the
//! tools read it from and, optionally, the commit its part of a change is
//! compared with, and names that file in [`ENVIRONMENT`]:
//!
//! ```json
//! {
//!   "schema": 1,
//!   "repositories": [
//!     { "name": "our-apps", "checkout": "/home/me/work/our-apps", "base": "<commit>" },
//!     { "name": "tools", "checkout": "/home/me/.local/share/seeddesk/app-repositories/tools" }
//!   ]
//! }
//! ```
//!
//! Without the variable every tool sees SeedDesk's own apps and nothing else.
//! `scripts/app_location.py` is the reader on the tools' side and
//! `host_input_fixture.json` beside this file holds the two to one format. A
//! repository without a base has every job it reaches compared with nothing,
//! as on a canonical checkout: pending unless a gate already proved it.
//!
//! [`configured_clones`] is the one place that turns the person's
//! configuration into such a list: every co-developed repository's clone at
//! its checked-out commit, as both its checkout and its base, so a SeedDesk
//! change reaches the jobs of every app that uses what it changed while an
//! unchanged repository adds nothing of its own. A host that names a chat's
//! worktree instead of a clone replaces that one entry. An external
//! repository is never named: SeedDesk's gates do not build or test somebody
//! else's code. It, and a clone that cannot stand for a commit, is left out
//! and said so, and never makes a gate fail.

use crate::configuration::{self, RepositoryTrust};
use crate::holds::{self, Binding, HoldKind, HoldOutcome};
use crate::locations::Locations;
use crate::name::RepositoryName;
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::process::{Command, Stdio};
use std::{fmt, io, path::Path, path::PathBuf};

pub const ENVIRONMENT: &str = "SEEDDESK_APP_REPOSITORIES";

pub const HOST_INPUT_SCHEMA: u32 = 1;

pub const MAX_HOST_INPUT_BYTES: usize = 256 * 1024;

pub const MAX_HOST_REPOSITORIES: usize = crate::configuration::MAX_REPOSITORIES;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostRepository {
    pub name: RepositoryName,
    /// The checkout the tools read the repository from: an absolute,
    /// normalized path.
    pub checkout: PathBuf,
    /// The exact commit the repository's part of a change is compared with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostInput {
    pub repositories: Vec<HostRepository>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    schema: u32,
    repositories: Vec<HostRepository>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct HostInputError(String);

impl fmt::Display for HostInputError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for HostInputError {}

fn exact_commit(text: &str) -> bool {
    configuration::is_valid_commit(text)
}

fn normalized_absolute(path: &Path) -> bool {
    use std::path::Component;
    path.is_absolute()
        && path.as_os_str().len() > 1
        && !path.as_os_str().as_encoded_bytes().ends_with(b"/")
        && !path.as_os_str().as_encoded_bytes().contains(&0)
        && !path
            .as_os_str()
            .as_encoded_bytes()
            .windows(2)
            .any(|pair| pair == b"//")
        && path
            .components()
            .all(|component| matches!(component, Component::RootDir | Component::Normal(_)))
}

impl HostInput {
    pub fn new(repositories: Vec<HostRepository>) -> Result<Self, HostInputError> {
        let input = Self { repositories };
        input.validate()?;
        Ok(input)
    }

    /// Whether every repository is one the tools accept: at most
    /// [`MAX_HOST_REPOSITORIES`], each name once, each checkout absolute and
    /// normalized, each base an exact commit.
    pub fn validate(&self) -> Result<(), HostInputError> {
        if self.repositories.len() > MAX_HOST_REPOSITORIES {
            return Err(HostInputError(format!(
                "a host input names at most {MAX_HOST_REPOSITORIES} repositories"
            )));
        }
        for (index, repository) in self.repositories.iter().enumerate() {
            if self.repositories[..index]
                .iter()
                .any(|earlier| earlier.name == repository.name)
            {
                return Err(HostInputError(format!(
                    "the host input names the repository {} twice",
                    repository.name.as_str()
                )));
            }
            if !normalized_absolute(&repository.checkout) {
                return Err(HostInputError(format!(
                    "the checkout of repository {} must be an absolute, normalized path",
                    repository.name.as_str()
                )));
            }
            if let Some(base) = &repository.base {
                if !exact_commit(base) {
                    return Err(HostInputError(format!(
                        "the base of repository {} must be an exact commit",
                        repository.name.as_str()
                    )));
                }
            }
        }
        Ok(())
    }

    pub fn parse(bytes: &[u8]) -> Result<Self, HostInputError> {
        if bytes.len() > MAX_HOST_INPUT_BYTES {
            return Err(HostInputError(format!(
                "a host input is at most {MAX_HOST_INPUT_BYTES} bytes"
            )));
        }
        let document: Document = serde_json::from_slice(bytes)
            .map_err(|error| HostInputError(format!("the host input is not valid ({error})")))?;
        if document.schema != HOST_INPUT_SCHEMA {
            return Err(HostInputError(format!(
                "the host input is format {}, and this SeedDesk reads format {HOST_INPUT_SCHEMA}",
                document.schema
            )));
        }
        Self::new(document.repositories)
    }

    pub fn to_json(&self) -> String {
        let document = Document {
            schema: HOST_INPUT_SCHEMA,
            repositories: self.repositories.clone(),
        };
        let mut text =
            serde_json::to_string_pretty(&document).expect("a host input always serializes");
        text.push('\n');
        text
    }

    pub fn write(&self, path: &Path) -> io::Result<()> {
        self.validate()
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        seeddesk_atomic_file::write(path, self.to_json())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LeftOutReason {
    /// It is an external repository, which SeedDesk's gates never build or
    /// test.
    External,
    NoClone,
    NoCommit,
    Uncommitted,
    Unreadable(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeftOut {
    pub name: RepositoryName,
    pub reason: LeftOutReason,
}

impl fmt::Display for LeftOut {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = self.name.as_str();
        match &self.reason {
            LeftOutReason::External => write!(formatter, "{name} is an external repository"),
            LeftOutReason::NoClone => write!(formatter, "{name} has no clone yet"),
            LeftOutReason::NoCommit => write!(formatter, "{name} has no commit yet"),
            LeftOutReason::Uncommitted => {
                write!(formatter, "{name}'s clone holds changes nobody committed")
            }
            LeftOutReason::Unreadable(detail) => {
                write!(formatter, "{name}'s clone cannot be read ({detail})")
            }
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConfiguredClones {
    /// Every co-developed repository whose clone stands at a commit, in the
    /// order the person listed them: the clone as its checkout, that commit as
    /// its base.
    pub repositories: Vec<HostRepository>,
    pub left_out: Vec<LeftOut>,
    /// Why the configuration could not be read, when it could not: nothing
    /// is named then.
    pub unreadable_configuration: Option<String>,
}

/// Collects co-developed clones at their clean checked-out commits (checkout and base); skips
/// external repos untouched and records missing/empty/uncommitted/unreadable clones or config
/// errors without failing gates. Runs Git strictly read-only (no prompt, optional lock, fsmonitor,
/// or discovery above the store).
pub fn configured_clones(locations: &Locations) -> ConfiguredClones {
    let configuration = match configuration::read(locations) {
        Ok(configuration) => configuration,
        Err(error) => {
            return ConfiguredClones {
                unreadable_configuration: Some(format!(
                    "the Asset Repositories configuration {} cannot be used: {error}",
                    locations.configuration().display()
                )),
                ..ConfiguredClones::default()
            }
        }
    };
    let mut clones = ConfiguredClones::default();
    for entry in configuration.repositories {
        if entry.trust == RepositoryTrust::External {
            clones.left_out.push(LeftOut {
                name: entry.name,
                reason: LeftOutReason::External,
            });
            continue;
        }
        let checkout = locations.clone_directory(&entry.name);
        match clone_commit(locations, &checkout) {
            Ok(commit) => clones.repositories.push(HostRepository {
                name: entry.name,
                checkout,
                base: Some(commit),
            }),
            Err(reason) => clones.left_out.push(LeftOut {
                name: entry.name,
                reason,
            }),
        }
    }
    clones
}

impl ConfiguredClones {
    /// Hold every named clone for `holder`'s gate, so nothing retires it
    /// while the gate reads it. A clone that is gone by now, or that cannot
    /// be held, is left out instead.
    pub fn hold(
        &mut self,
        locations: &Locations,
        holder: &str,
        binding: Binding,
        now_unix_ms: u64,
    ) {
        let mut held = Vec::with_capacity(self.repositories.len());
        for repository in std::mem::take(&mut self.repositories) {
            match holds::hold(
                locations,
                &repository.name,
                HoldKind::Gate,
                holder,
                binding,
                now_unix_ms,
            ) {
                Ok(HoldOutcome::Held) => held.push(repository),
                Ok(HoldOutcome::NoClone) => self.left_out.push(LeftOut {
                    name: repository.name,
                    reason: LeftOutReason::NoClone,
                }),
                Err(error) => self.left_out.push(LeftOut {
                    name: repository.name,
                    reason: LeftOutReason::Unreadable(format!("it could not be held: {error}")),
                }),
            }
        }
        self.repositories = held;
    }

    /// Release `holder`'s gate holds on every named clone. A hold that cannot
    /// be released only keeps a clone longer.
    pub fn release(&self, locations: &Locations, holder: &str) {
        for repository in &self.repositories {
            let _ = holds::release(locations, &repository.name, HoldKind::Gate, holder);
        }
    }

    pub fn host_input(&self) -> Result<HostInput, HostInputError> {
        HostInput::new(self.repositories.clone())
    }

    pub fn notes(&self) -> Vec<String> {
        let mut notes = Vec::new();
        if let Some(problem) = &self.unreadable_configuration {
            notes.push(format!("No asset repository is tested: {problem}."));
        }
        notes.extend(self.left_out.iter().map(|left_out| {
            format!("The asset repository {left_out}, so this gate leaves it out.")
        }));
        notes
    }
}

fn clone_commit(locations: &Locations, checkout: &Path) -> Result<String, LeftOutReason> {
    match std::fs::symlink_metadata(checkout.join(".git")) {
        Ok(_) if checkout.is_dir() => {}
        Ok(_) => return Err(LeftOutReason::NoClone),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(LeftOutReason::NoClone)
        }
        Err(error) => return Err(LeftOutReason::Unreadable(error.to_string())),
    }
    if !normalized_absolute(checkout) {
        return Err(LeftOutReason::Unreadable(format!(
            "{} is no absolute, normalized path, so set HOME to one",
            checkout.display()
        )));
    }
    let output = read_only_git(locations, checkout)
        .args(["rev-parse", "--verify", "--quiet", "HEAD^{commit}"])
        .stdin(Stdio::null())
        .output()
        .map_err(|error| LeftOutReason::Unreadable(format!("Git could not run: {error}")))?;
    let commit = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    match output.status.code() {
        Some(0) if exact_commit(&commit) => {}
        // `--verify --quiet` answers 1 and says nothing for a branch with no
        // commit yet.
        Some(1) if commit.is_empty() && output.stderr.is_empty() => {
            return Err(LeftOutReason::NoCommit)
        }
        _ => {
            return Err(LeftOutReason::Unreadable(crate::bounded_text(
                &String::from_utf8_lossy(&output.stderr),
                512,
            )))
        }
    }
    // The same question the job model asks before it takes a checkout as a
    // commit (`repository_is_clean`). Only whether Git prints anything at
    // all matters, so nothing past its first byte is read.
    let mut status = read_only_git(locations, checkout)
        .args(["status", "--porcelain", "--untracked-files=normal"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| LeftOutReason::Unreadable(format!("Git could not run: {error}")))?;
    let mut first = [0_u8; 1];
    let printed = status
        .stdout
        .take()
        .map(|mut stdout| stdout.read(&mut first))
        .transpose()
        .map_err(|error| LeftOutReason::Unreadable(error.to_string()))?
        .unwrap_or(0);
    let exit = status
        .wait()
        .map_err(|error| LeftOutReason::Unreadable(error.to_string()))?;
    if printed > 0 {
        return Err(LeftOutReason::Uncommitted);
    }
    if !exit.success() {
        return Err(LeftOutReason::Unreadable(format!(
            "git status exited with {exit}"
        )));
    }
    Ok(commit)
}

fn read_only_git(locations: &Locations, checkout: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .arg("--no-optional-locks")
        .args(["-c", "core.fsmonitor=false"])
        .arg("-C")
        .arg(checkout)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "")
        .env("SSH_ASKPASS_REQUIRE", "never")
        .env("GIT_CEILING_DIRECTORIES", locations.store())
        .env("LC_ALL", "C");
    for inherited in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_NAMESPACE",
    ] {
        command.env_remove(inherited);
    }
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repository(name: &str, checkout: &str, base: Option<&str>) -> HostRepository {
        HostRepository {
            name: RepositoryName::parse(name).unwrap(),
            checkout: PathBuf::from(checkout),
            base: base.map(str::to_owned),
        }
    }

    /// The fixture `scripts/app_location.py`'s tests read too: what one side
    /// writes, the other reads.
    #[test]
    fn the_shared_fixture_reads_as_the_tools_read_it() {
        let input = HostInput::parse(include_bytes!("host_input_fixture.json")).unwrap();
        assert_eq!(
            input.repositories,
            [
                repository(
                    "our-apps",
                    "/home/someone/work/our-apps",
                    Some("0123456789abcdef0123456789abcdef01234567")
                ),
                repository("tools.v2", "/srv/clones/tools", None),
            ]
        );
        assert_eq!(HostInput::parse(input.to_json().as_bytes()).unwrap(), input);
    }

    #[test]
    fn a_host_input_refuses_what_a_tool_could_not_use() {
        for (repositories, why) in [
            (
                vec![repository("a", "/x", None), repository("a", "/y", None)],
                "twice",
            ),
            (vec![repository("a", "relative/path", None)], "absolute"),
            (vec![repository("a", "/x/../y", None)], "absolute"),
            (vec![repository("a", "/x/", None)], "absolute"),
            (vec![repository("a", "/x", Some("main"))], "exact commit"),
            (
                vec![repository("a", "/x", Some(&"A".repeat(40)))],
                "exact commit",
            ),
        ] {
            let error = HostInput::new(repositories).unwrap_err();
            assert!(error.to_string().contains(why), "{error}");
        }
        assert!(HostInput::parse(br#"{"schema": 2, "repositories": []}"#)
            .unwrap_err()
            .to_string()
            .contains("format 2"));
        assert!(
            HostInput::parse(
                br#"{"schema": 1, "repositories": [{"name": "seeddesk", "checkout": "/x"}]}"#
            )
            .is_err(),
            "SeedDesk's own name is reserved"
        );
        assert!(HostInput::parse(
            br#"{"schema": 1, "repositories": [{"name": "a", "checkout": "/x", "branch": "main"}]}"#
        )
        .is_err());
    }

    #[test]
    fn a_written_host_input_is_read_back_whole() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("repositories.json");
        let input = HostInput::new(vec![repository(
            "our-apps",
            "/srv/our-apps",
            Some(&"b".repeat(64)),
        )])
        .unwrap();
        input.write(&path).unwrap();
        assert_eq!(
            HostInput::parse(&std::fs::read(&path).unwrap()).unwrap(),
            input
        );
    }

    /// A temporary home whose configuration lists `names`, and Git run the
    /// way a test needs it: no person's configuration, a fixed author.
    struct Home {
        _directory: tempfile::TempDir,
        locations: Locations,
    }

    impl Home {
        fn listing(names: &[&str]) -> Self {
            Self::listing_trusted(
                &names
                    .iter()
                    .map(|name| (*name, RepositoryTrust::CoDev))
                    .collect::<Vec<_>>(),
            )
        }

        fn listing_trusted(entries: &[(&str, RepositoryTrust)]) -> Self {
            let directory = tempfile::tempdir().unwrap();
            let locations = Locations::under_home(directory.path());
            let configuration = configuration::Configuration {
                repositories: entries
                    .iter()
                    .map(|(name, trust)| configuration::RepositoryEntry {
                        name: RepositoryName::parse(name).unwrap(),
                        url: format!("https://example.invalid/{name}.git"),
                        branch: None,
                        trust: *trust,
                        approved_commit: None,
                    })
                    .collect(),
            };
            std::fs::create_dir_all(locations.configuration_directory()).unwrap();
            seeddesk_atomic_file::write(
                locations.configuration(),
                configuration::render(&configuration),
            )
            .unwrap();
            Self {
                _directory: directory,
                locations,
            }
        }

        fn clone_of(&self, name: &str) -> PathBuf {
            let clone = self
                .locations
                .clone_directory(&RepositoryName::parse(name).unwrap());
            std::fs::create_dir_all(&clone).unwrap();
            git(&clone, &["init", "-q", "-b", "main"]);
            clone
        }

        fn commit(&self, clone: &Path, file: &str) -> String {
            seeddesk_atomic_file::write(clone.join(file), file).unwrap();
            git(clone, &["add", "-A"]);
            git(clone, &["commit", "-q", "-m", file]);
            git(clone, &["rev-parse", "HEAD"])
        }
    }

    fn git(directory: &Path, arguments: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(directory)
            .args(arguments)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {arguments:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    #[test]
    fn every_clone_at_a_commit_is_named_as_its_checkout_and_base_and_the_rest_are_said() {
        let home = Home::listing(&["ready", "missing", "unborn", "edited", "broken", "later"]);
        let ready = home.clone_of("ready");
        let ready_commit = home.commit(&ready, "app");
        home.clone_of("unborn");
        let edited = home.clone_of("edited");
        home.commit(&edited, "app");
        seeddesk_atomic_file::write(edited.join("loose"), "nobody committed this").unwrap();
        let broken = home
            .locations
            .clone_directory(&RepositoryName::parse("broken").unwrap());
        std::fs::create_dir_all(broken.join(".git")).unwrap();
        let later = home.clone_of("later");
        let later_commit = home.commit(&later, "app");

        let clones = configured_clones(&home.locations);
        assert_eq!(clones.unreadable_configuration, None);
        assert_eq!(
            clones.repositories,
            [
                HostRepository {
                    name: RepositoryName::parse("ready").unwrap(),
                    checkout: ready,
                    base: Some(ready_commit),
                },
                HostRepository {
                    name: RepositoryName::parse("later").unwrap(),
                    checkout: later,
                    base: Some(later_commit),
                },
            ],
            "the person's order, each clone at its own commit"
        );
        let left_out = clones
            .left_out
            .iter()
            .map(|left_out| (left_out.name.as_str(), &left_out.reason))
            .collect::<Vec<_>>();
        assert_eq!(left_out[0], ("missing", &LeftOutReason::NoClone));
        assert_eq!(left_out[1], ("unborn", &LeftOutReason::NoCommit));
        assert_eq!(left_out[2], ("edited", &LeftOutReason::Uncommitted));
        assert_eq!(left_out[3].0, "broken");
        assert!(
            matches!(left_out[3].1, LeftOutReason::Unreadable(_)),
            "{:?}",
            left_out[3]
        );
        assert_eq!(left_out.len(), 4);
        let notes = clones.notes();
        assert_eq!(
            notes[0],
            "The asset repository missing has no clone yet, so this gate leaves it out."
        );
        assert!(notes[2].contains("changes nobody committed"), "{notes:?}");

        let input = clones.host_input().unwrap();
        let path = home.locations.store().join("gate.json");
        input.write(&path).unwrap();
        assert_eq!(
            HostInput::parse(&std::fs::read(&path).unwrap()).unwrap(),
            input
        );
    }

    #[test]
    fn an_external_repository_is_left_out_without_looking_at_its_clone() {
        let home = Home::listing_trusted(&[
            ("theirs", RepositoryTrust::External),
            ("ours", RepositoryTrust::CoDev),
        ]);
        let theirs = home.clone_of("theirs");
        home.commit(&theirs, "app");
        seeddesk_atomic_file::write(theirs.join("loose"), "nobody committed this").unwrap();
        let ours = home.clone_of("ours");
        let ours_commit = home.commit(&ours, "app");

        let mut clones = configured_clones(&home.locations);
        assert_eq!(
            clones.repositories,
            [HostRepository {
                name: RepositoryName::parse("ours").unwrap(),
                checkout: ours,
                base: Some(ours_commit),
            }]
        );
        assert_eq!(
            clones.left_out,
            [LeftOut {
                name: RepositoryName::parse("theirs").unwrap(),
                reason: LeftOutReason::External,
            }],
            "an external repository is left out as external, never for its clone's state"
        );
        assert_eq!(
            clones.notes(),
            ["The asset repository theirs is an external repository, so this gate leaves it out."]
        );

        clones.hold(&home.locations, "merge-manager", Binding::ThisProcess, 7);
        assert!(
            holds::holds(&home.locations, &RepositoryName::parse("theirs").unwrap())
                .unwrap()
                .is_empty(),
            "a gate holds no external repository's clone"
        );
        clones.release(&home.locations, "merge-manager");
        assert_eq!(clones.host_input().unwrap().repositories.len(), 1);
    }

    #[test]
    fn an_unreadable_configuration_names_nothing_and_says_why() {
        let home = Home::listing(&[]);
        seeddesk_atomic_file::write(home.locations.configuration(), "{ not json").unwrap();
        let clones = configured_clones(&home.locations);
        assert!(clones.repositories.is_empty());
        assert!(clones.left_out.is_empty());
        let notes = clones.notes();
        assert_eq!(notes.len(), 1);
        assert!(
            notes[0]
                .starts_with("No asset repository is tested: the Asset Repositories configuration"),
            "{notes:?}"
        );
        assert_eq!(
            configured_clones(&Locations::under_home(Path::new("/nonexistent-home"))),
            ConfiguredClones::default(),
            "no configuration lists no repository"
        );
    }

    #[test]
    fn a_gate_holds_what_it_names_and_leaves_out_a_clone_retired_meanwhile() {
        let home = Home::listing(&["kept", "gone"]);
        let kept = home.clone_of("kept");
        home.commit(&kept, "app");
        let gone = home.clone_of("gone");
        home.commit(&gone, "app");
        let mut clones = configured_clones(&home.locations);
        assert_eq!(clones.repositories.len(), 2);
        std::fs::remove_dir_all(&gone).unwrap();

        clones.hold(&home.locations, "merge-manager", Binding::ThisProcess, 7);
        assert_eq!(
            clones
                .repositories
                .iter()
                .map(|repository| repository.name.as_str())
                .collect::<Vec<_>>(),
            ["kept"]
        );
        assert_eq!(
            clones.left_out,
            [LeftOut {
                name: RepositoryName::parse("gone").unwrap(),
                reason: LeftOutReason::NoClone,
            }]
        );
        let name = RepositoryName::parse("kept").unwrap();
        let recorded = holds::holds(&home.locations, &name).unwrap();
        assert_eq!(recorded.len(), 1);
        let record = recorded[0].record.as_ref().unwrap();
        assert_eq!(
            (record.kind, record.holder.as_str()),
            (HoldKind::Gate, "merge-manager")
        );
        assert!(recorded[0].live());

        clones.release(&home.locations, "merge-manager");
        assert!(holds::holds(&home.locations, &name).unwrap().is_empty());
    }

    #[test]
    fn a_hold_bound_to_another_process_ends_with_that_process() {
        let home = Home::listing(&["kept"]);
        let kept = home.clone_of("kept");
        home.commit(&kept, "app");
        let name = RepositoryName::parse("kept").unwrap();
        let mut child = Command::new("cat").stdin(Stdio::piped()).spawn().unwrap();
        let mut clones = configured_clones(&home.locations);
        clones.hold(
            &home.locations,
            "canonical-check",
            Binding::Process(child.id()),
            7,
        );
        assert_eq!(clones.repositories.len(), 1);
        let recorded = holds::holds(&home.locations, &name).unwrap();
        assert_eq!(
            recorded[0].record.as_ref().unwrap().process.unwrap().pid,
            child.id()
        );
        assert!(recorded[0].live(), "the process it names still runs");
        drop(child.stdin.take());
        child.wait().unwrap();
        assert!(!holds::holds(&home.locations, &name).unwrap()[0].live());
    }
}
