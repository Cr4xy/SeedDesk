//! Which asset repository commits the merge manager landed, or is landing,
//! and the SeedDesk commit its gate validated each one with.
//!
//! The merge manager lands a batch's repositories first and canonical
//! SeedDesk a few seconds later. Before it moves a clone's branch it records,
//! in its own state, the commit it moves the branch to (the repository
//! integration's `landing_oid`, its `unpushed_oid` once landed) and the
//! SeedDesk commit that work goes with (`repository_pushes_follow`), which
//! stays until the repository's remote received the work. The Mutator's builder
//! of repository apps reads that record here so it builds a landed commit
//! only against SeedDesk the landing validated it with, never against the
//! half-merged state between the two landings.
//!
//! The record is the manager's; this reads only the fields it names and lets
//! the rest of the state change freely. A state that cannot be read names no
//! landing, and the builder builds as it would without one.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::merge_manager_protocol::RepositoryIntegration;

/// The merge manager's state directory below a repository's common Git
/// directory, unless it was started with a directory of its own.
pub const STATE_SUBDIRECTORY: &str = "seeddesk/merge-manager";
pub const STATE_FILE: &str = "state.json";
const MAX_STATE_BYTES: u64 = 64 * 1024 * 1024;

/// One asset repository commit a landing moved its clone's branch to, or is
/// moving it to, and the SeedDesk commit the gate validated it with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepositoryLanding {
    pub commit: String,
    pub seeddesk: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RepositoryLandings {
    /// Each repository's latest landing whose work its remote has not
    /// received yet, by repository name.
    pub repositories: BTreeMap<String, RepositoryLanding>,
    /// SeedDesk's integration commit, which lands after the repositories
    /// once validated.
    pub seeddesk_integration: Option<String>,
}

#[derive(Deserialize)]
struct StateView {
    integration: IntegrationView,
    #[serde(default)]
    repository_pushes_follow: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct IntegrationView {
    #[serde(default)]
    oid: Option<String>,
    #[serde(default)]
    repositories: Vec<RepositoryIntegration>,
}

#[must_use]
pub fn state_path(common: &Path) -> PathBuf {
    common.join(STATE_SUBDIRECTORY).join(STATE_FILE)
}

pub fn parse(bytes: &[u8]) -> Result<RepositoryLandings, serde_json::Error> {
    let state: StateView = serde_json::from_slice(bytes)?;
    let mut repositories = BTreeMap::new();
    for (name, seeddesk) in state.repository_pushes_follow {
        let Some(commit) = state
            .integration
            .repositories
            .iter()
            .find(|integration| integration.name == name)
            .and_then(|integration| {
                integration
                    .landing_oid
                    .clone()
                    .or_else(|| integration.unpushed_oid.clone())
            })
        else {
            continue;
        };
        repositories.insert(name, RepositoryLanding { commit, seeddesk });
    }
    Ok(RepositoryLandings {
        repositories,
        seeddesk_integration: state.integration.oid,
    })
}

pub fn read(common: &Path) -> Result<RepositoryLandings, String> {
    use std::io::Read;

    let path = state_path(common);
    #[allow(clippy::disallowed_methods)]
    // host-open: the manager's landing record in the shared state, which every sandbox masks or sees read-only
    let file = match std::fs::File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(RepositoryLandings::default())
        }
        Err(error) => return Err(format!("open {}: {error}", path.display())),
    };
    let mut bytes = Vec::new();
    file.take(MAX_STATE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("read {}: {error}", path.display()))?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_STATE_BYTES {
        return Err(format!(
            "{} is larger than {MAX_STATE_BYTES} bytes",
            path.display()
        ));
    }
    parse(&bytes).map_err(|error| format!("read {}: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn integration(name: &str, landing: Option<&str>, unpushed: Option<&str>) -> serde_json::Value {
        serde_json::json!({
            "name": name,
            "branch": "main",
            "reference": "refs/seeddesk/merge-manager/0123/integration",
            "worktree": "/nowhere",
            "base_oid": unpushed,
            "oid": landing.or(unpushed),
            "validated_oid": landing.or(unpushed),
            "landing_oid": landing,
            "unpushed_oid": unpushed,
        })
    }

    #[test]
    fn a_landing_names_the_commit_it_moves_a_branch_to_and_the_seeddesk_it_goes_with() {
        let state = serde_json::json!({
            "schema": 99,
            "something_new": true,
            "integration": {
                "reference": "refs/seeddesk/merge-manager/integration",
                "oid": "s".repeat(40),
                "repositories": [
                    integration("landing", Some(&"c".repeat(40)), None),
                    integration("landed", None, Some(&"d".repeat(40))),
                    integration("pushed", None, None),
                ],
                "a_field_it_never_reads": 1,
            },
            "repository_pushes_follow": {
                "landing": "s".repeat(40),
                "landed": "t".repeat(40),
                "pushed": "u".repeat(40),
                "gone": "v".repeat(40),
            },
        });
        let landings = parse(&serde_json::to_vec(&state).unwrap()).unwrap();
        assert_eq!(
            landings,
            RepositoryLandings {
                repositories: BTreeMap::from([
                    (
                        "landed".to_owned(),
                        RepositoryLanding {
                            commit: "d".repeat(40),
                            seeddesk: "t".repeat(40),
                        }
                    ),
                    (
                        "landing".to_owned(),
                        RepositoryLanding {
                            commit: "c".repeat(40),
                            seeddesk: "s".repeat(40),
                        }
                    ),
                ]),
                seeddesk_integration: Some("s".repeat(40)),
            }
        );
    }

    #[test]
    fn a_manager_without_state_landed_nothing() {
        let directory = tempfile::tempdir().unwrap();
        assert_eq!(
            read(directory.path()).unwrap(),
            RepositoryLandings::default()
        );
        let path = state_path(directory.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(&path, b"{").unwrap();
        assert!(read(directory.path()).is_err());
    }
}
