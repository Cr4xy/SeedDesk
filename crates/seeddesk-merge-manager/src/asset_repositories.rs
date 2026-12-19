//! The asset repositories the manager's gates test, and what archived chats
//! keep in them.
//!
//! Every validation names each configured repository's clone at its
//! checked-out commit to its gates, as both the checkout and the base
//! (`seeddesk_asset_repositories::host_input::configured_clones`): a change to a
//! shared crate runs the jobs of every repository app that uses it, through
//! the groups each app joins, while an unchanged repository adds nothing of
//! its own. The gates see the clones read-only, and the manager holds each one
//! for the whole validation so nothing retires it underneath them. A clone
//! that cannot stand for a commit is left out and said so among the manager's
//! events. An integration with work must be held and named to the gate before
//! validation can proceed.
//!
//! The runtime a landing keeps stays SeedDesk's alone: the gate composes what
//! it hands over without the repositories (`scripts/test_job_gate.py`), and
//! the landing classifies only SeedDesk's own range. Beside that runtime the
//! gate builds the payloads of the apps the integrated repository work
//! changes and keeps them in the runtime component store under their job
//! keys, the keys the Mutator's builder computes for the landed pair, which it
//! then installs without compiling anything ([`changed_repository_apps`]).

use super::*;
use seeddesk_workflow::worktree_storage::removal;
use std::collections::BTreeSet;

use seeddesk_asset_repositories::{
    chat_worktrees,
    holds::Binding,
    host_input::{self, ConfiguredClones},
    Locations,
};
use seeddesk_core::repository_apps::AssetRepositoryCheckout;

/// Where the host input appears inside a validation's sandbox, whose `/run`
/// is its own.
pub(super) const SANDBOX_HOST_INPUT: &str =
    seeddesk_core::locations::MERGE_MANAGER_APP_REPOSITORIES_INPUT;

/// The Asset Repositories configuration and clones of the person this manager runs
/// for. A unit test sees none unless it gives a home of its own.
pub(super) fn asset_repository_locations() -> Option<Locations> {
    #[cfg(test)]
    {
        None
    }
    #[cfg(not(test))]
    {
        Locations::of_this_user().ok()
    }
}

/// The asset repositories one validation tests, each clone held until this is
/// dropped.
pub(super) struct ValidationRepositories {
    locations: Option<Locations>,
    clones: ConfiguredClones,
    /// The clone of every repository read from an integration worktree,
    /// which that worktree's Git directory lives in.
    integrated_clones: Vec<PathBuf>,
    holder: String,
    host_input: Option<PathBuf>,
}

impl ValidationRepositories {
    /// The configured clones, each held for this validation, with every
    /// repository the manager integrates work in read from its integration
    /// worktree instead, compared with where its clone's branch stood.
    pub(super) fn prepare(paths: &ManagerPaths, integrations: &[RepositoryIntegration]) -> Self {
        let holder = format!("merge-manager-{}", std::process::id());
        let Some(locations) = paths.asset_repositories.clone() else {
            return Self {
                locations: None,
                clones: ConfiguredClones::default(),
                integrated_clones: Vec::new(),
                holder,
                host_input: None,
            };
        };
        let mut clones = host_input::configured_clones(&locations);
        let mut integrated = integrated_host_repositories(integrations);
        // An integrated repository the configuration no longer lists, or whose
        // clone has no commit yet, is held like the others.
        let mut extra = ConfiguredClones {
            repositories: integrated
                .iter()
                .filter(|repository| {
                    clones
                        .repositories
                        .iter()
                        .all(|clone| clone.name != repository.name)
                })
                .cloned()
                .collect(),
            ..ConfiguredClones::default()
        };
        clones.hold(&locations, &holder, Binding::ThisProcess, unix_millis());
        extra.hold(&locations, &holder, Binding::ThisProcess, unix_millis());
        integrated.retain(|repository| {
            clones
                .repositories
                .iter()
                .chain(&extra.repositories)
                .any(|held| held.name == repository.name)
        });
        let mut integrated_clones = Vec::new();
        for repository in integrated {
            integrated_clones.push(locations.clone_directory(&repository.name));
            clones
                .left_out
                .retain(|left_out| left_out.name != repository.name);
            match clones
                .repositories
                .iter_mut()
                .find(|clone| clone.name == repository.name)
            {
                Some(clone) => *clone = repository,
                None => clones.repositories.push(repository),
            }
        }
        clones.left_out.extend(extra.left_out);
        Self {
            locations: Some(locations),
            clones,
            integrated_clones,
            holder,
            host_input: None,
        }
    }

    /// Unlike an unchanged configured clone, work awaiting landing may never
    /// be left out of the gate that will mark it validated.
    pub(super) fn require_integrations_held(
        &self,
        integrations: &[RepositoryIntegration],
    ) -> Result<()> {
        for integration in integrations
            .iter()
            .filter(|integration| integration.has_work())
        {
            if !self.clones.repositories.iter().any(|held| {
                held.name.as_str() == integration.name && held.checkout == integration.worktree
            }) {
                let detail = self
                    .clones
                    .left_out
                    .iter()
                    .find(|left_out| left_out.name.as_str() == integration.name)
                    .map(|left_out| format!(": {left_out}"))
                    .unwrap_or_default();
                bail!(
                    "the asset repository {} has work to validate but could not be held{detail}",
                    integration.name
                );
            }
        }
        Ok(())
    }

    pub(super) fn checkouts(&self) -> Vec<AssetRepositoryCheckout> {
        self.clones
            .repositories
            .iter()
            .map(|repository| AssetRepositoryCheckout {
                name: repository.name.as_str().to_owned(),
                checkout: repository.checkout.clone(),
            })
            .collect()
    }

    /// Write the host input every stage of this validation reads to `path`.
    /// An unwritten input is a missing validation prerequisite.
    pub(super) fn write_host_input(&mut self, path: &Path) -> Result<()> {
        self.host_input = None;
        if self.clones.repositories.is_empty() {
            return Ok(());
        }
        self.clones
            .host_input()?
            .write(path)
            .with_context(|| format!("write the asset repository list to {}", path.display()))?;
        self.host_input = Some(path.to_path_buf());
        Ok(())
    }

    /// One sentence for every repository this validation leaves out.
    pub(super) fn notes(&self) -> Vec<String> {
        self.clones.notes()
    }

    /// Show a stage the host input and every clone it names, read-only.
    pub(super) fn configure_sandbox(&self, command: &mut Command) {
        let Some(host_input) = &self.host_input else {
            return;
        };
        command
            .arg("--ro-bind")
            .arg(host_input)
            .arg(SANDBOX_HOST_INPUT);
        for repository in &self.clones.repositories {
            command
                .arg("--ro-bind")
                .arg(&repository.checkout)
                .arg(&repository.checkout);
        }
        for clone in &self.integrated_clones {
            command.arg("--ro-bind").arg(clone).arg(clone);
        }
    }

    pub(super) fn configure_unsandboxed_environment(&self, command: &mut Command) {
        if let Some(host_input) = &self.host_input {
            command.env(host_input::ENVIRONMENT, host_input);
        }
    }

    /// Name the host input to a stage whose environment was cleared.
    pub(super) fn configure_environment(&self, command: &mut Command) {
        if self.host_input.is_some() {
            command.env(host_input::ENVIRONMENT, SANDBOX_HOST_INPUT);
        }
    }
}

const MAX_ACCEPTED_REPOSITORIES_BYTES: u64 = 64 * 1024;
const ACCEPTED_REPOSITORIES_VERSION: u64 = 1;

/// What a passing gate declares it accepted, in
/// `.artifacts/gate-progress/<attempt>/accepted-repositories.json`, as
/// `scripts/test_job_gate.py` writes it. Unknown fields are ignored.
#[derive(Deserialize)]
struct AcceptedRepositories {
    version: u64,
    seeddesk: String,
    repositories: Vec<DeclaredRepository>,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
pub(super) struct DeclaredRepository {
    pub(super) name: String,
    pub(super) commit: String,
    pub(super) apps: Vec<String>,
}

/// One repository commit a passing validation accepted, as the host
/// confirmed it, with the apps of its checkout the gate declared.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct ConfirmedPair {
    pub(super) name: String,
    pub(super) commit: String,
    pub(super) apps: Vec<String>,
}

/// The pairs a gate declared, or `None` when there is no declaration to
/// take: a missing, unreadable, oversized or non-regular file, another form,
/// or one declared for another SeedDesk commit.
fn read_declaration(
    scratch: &Path,
    attempt_identity: &str,
    integration_oid: &str,
) -> Option<Vec<DeclaredRepository>> {
    let bytes = gate_outputs::read(
        scratch,
        &gate_outputs::accepted_repositories(attempt_identity),
        MAX_ACCEPTED_REPOSITORIES_BYTES,
    )
    .ok()?;
    if bytes.len() as u64 > MAX_ACCEPTED_REPOSITORIES_BYTES {
        return None;
    }
    parse_declaration(&bytes, integration_oid)
}

pub(super) fn parse_declaration(
    bytes: &[u8],
    integration_oid: &str,
) -> Option<Vec<DeclaredRepository>> {
    let declaration: AcceptedRepositories = serde_json::from_slice(bytes).ok()?;
    (declaration.version == ACCEPTED_REPOSITORIES_VERSION
        && declaration.seeddesk == integration_oid)
        .then_some(declaration.repositories)
}

fn app_folders(checkout: &Path) -> BTreeSet<String> {
    let mut apps = BTreeSet::new();
    let Ok(entries) = fs::read_dir(checkout) else {
        return apps;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        if entry
            .path()
            .join(seeddesk_asset_repositories::assets::APP_MANIFEST)
            .is_file()
        {
            apps.insert(name.to_owned());
        }
    }
    apps
}

impl ValidationRepositories {
    /// Cross-checks gate-declared repository commits and checkout app folders against host state,
    /// never adding pairs or apps: integrations use their validated commit, and other repos use
    /// their held clone commit only if still configured, clean, and co-developed.
    pub(super) fn confirmed_pairs(
        &self,
        scratch: &Path,
        attempt_identity: &str,
        integration_oid: &str,
        integrations: &[RepositoryIntegration],
    ) -> Vec<ConfirmedPair> {
        let Some(declared) = read_declaration(scratch, attempt_identity, integration_oid) else {
            return Vec::new();
        };
        let mut fresh = None;
        let mut confirmed: Vec<ConfirmedPair> = Vec::new();
        for declared in declared {
            if confirmed.iter().any(|pair| pair.name == declared.name) {
                continue;
            }
            let checkout = if let Some(integration) = integrations
                .iter()
                .find(|integration| integration.name == declared.name && integration.oid.is_some())
            {
                if integration.oid.as_deref() != Some(declared.commit.as_str()) {
                    continue;
                }
                integration.worktree.clone()
            } else {
                let Some(held) = self.clones.repositories.iter().find(|clone| {
                    clone.name.as_str() == declared.name
                        && clone.base.as_deref() == Some(declared.commit.as_str())
                }) else {
                    continue;
                };
                let Some(locations) = &self.locations else {
                    continue;
                };
                let fresh = fresh.get_or_insert_with(|| host_input::configured_clones(locations));
                if !fresh.repositories.iter().any(|clone| {
                    clone.name == held.name
                        && clone.checkout == held.checkout
                        && clone.base == held.base
                }) {
                    continue;
                }
                held.checkout.clone()
            };
            let folders = app_folders(&checkout);
            let mut apps: Vec<String> = declared
                .apps
                .into_iter()
                .filter(|app| folders.contains(app))
                .collect();
            apps.sort();
            apps.dedup();
            if apps.is_empty() {
                continue;
            }
            confirmed.push(ConfirmedPair {
                name: declared.name,
                commit: declared.commit,
                apps,
            });
        }
        confirmed
    }
}

impl Drop for ValidationRepositories {
    fn drop(&mut self) {
        if let Some(locations) = &self.locations {
            self.clones.release(locations, &self.holder);
        }
    }
}

/// Classifies preview scope with tested asset repos so crates/apps/ changes preview their apps; on
/// classification failure, logs why and falls back to SeedDesk's scope instead of blocking
/// validation.
pub(super) fn classify_validated_preview(
    shared: &Shared,
    repositories: &ValidationRepositories,
    changed_paths: &[String],
) -> Result<PreviewScope> {
    let worktree = &shared.paths.scratch_worktree;
    let checkouts = repositories.checkouts();
    if checkouts.is_empty() {
        return repository_apps::classify_preview(worktree, changed_paths);
    }
    match repository_apps::classify_preview_with_repositories(worktree, &checkouts, changed_paths) {
        Ok(preview) => Ok(preview),
        Err(error) => {
            shared.record_event(ManagerEventKind::Diagnostic {
                message: format!(
                    "the asset repositories could not be classified with this candidate, so its preview is SeedDesk's own: {error:#}"
                ),
            })?;
            repository_apps::classify_preview(worktree, changed_paths)
        }
    }
}

/// What a landing's gate builds once every pending job passed: what its
/// preview names (`PreviewScope::landing_hand_over`), and beside a runtime the
/// payloads of the asset repositories' apps the integration changes.
pub(super) struct LandingHandOver {
    pub(super) preview: PreviewScope,
    pub(super) repository_apps: Vec<String>,
}

impl LandingHandOver {
    /// Tell the gate `command` what to hand over, in the words
    /// `scripts/test-all.sh` and `scripts/test_job_gate.py` read.
    pub(super) fn configure(&self, command: &mut Command) {
        let hand_over = self.preview.landing_hand_over();
        command.env(seeddesk_core::gate_history::GATE_HAND_OVER_ENV, hand_over);
        if hand_over == "runtime" && !self.repository_apps.is_empty() {
            command.env(
                seeddesk_core::gate_history::GATE_HAND_OVER_REPOSITORY_APPS_ENV,
                self.repository_apps.join(" "),
            );
        }
    }
}

/// Finds asset-repo apps to prebuild beside the runtime (changed app files, or all apps on
/// top-level repo changes; excluding removed apps) to avoid 1-3 min/app later in the builder's
/// lowest pool class; on error, logs why and skips prebuilding.
pub(super) fn changed_repository_apps(
    shared: &Shared,
    repositories: &ValidationRepositories,
    repository_paths: &[String],
) -> Result<Vec<String>> {
    if repository_paths.is_empty() {
        return Ok(Vec::new());
    }
    let checkouts = repositories.checkouts();
    let preview = match repository_apps::classify_preview_with_repositories(
        &shared.paths.scratch_worktree,
        &checkouts,
        repository_paths,
    ) {
        Ok(preview) => preview,
        Err(error) => {
            shared.record_event(ManagerEventKind::Diagnostic {
                message: format!(
                    "the asset repositories' changed apps could not be told apart, so this gate builds none of their payloads: {error:#}"
                ),
            })?;
            return Ok(Vec::new());
        }
    };
    Ok(preview
        .application_ids()
        .iter()
        .filter(|identifier| {
            checkouts.iter().any(|checkout| {
                checkout
                    .checkout
                    .join(identifier.as_str())
                    .join(repository_apps::APP_MANIFEST)
                    .is_file()
            })
        })
        .cloned()
        .collect())
}

/// Remove worktree dirs without following symlinks before deleting private Git dirs; never pass
/// agent-writable workspace paths to git.
pub(super) fn retire_archived_chat_worktrees(
    locations: Option<&Locations>,
    identity: &str,
    workspace: &Path,
    recorded: &[String],
) -> Result<()> {
    let mut worktrees = recorded
        .iter()
        .filter(|name| name.as_str() != removal::WORKSPACE_SEEDDESK_WORKTREE)
        .cloned()
        .collect::<BTreeSet<_>>();
    if let Some(locations) = locations {
        worktrees.extend(
            chat_worktrees::registered_chat_worktrees(locations, workspace)
                .context("find an archived chat's worktrees in the asset repositories")?
                .into_iter()
                .map(String::from),
        );
    }
    if fs::symlink_metadata(workspace).is_ok() {
        for worktree in worktrees {
            removal::retire_workspace_entry(workspace, Path::new(&worktree))
                .with_context(|| format!("remove an archived chat's {worktree} worktree"))?;
        }
    }
    let Some(locations) = locations else {
        return Ok(());
    };
    let failures = chat_worktrees::retire_archived_chat(locations, identity, workspace)
        .context("retire an archived chat's worktrees and holds in the asset repositories")?;
    for failure in failures {
        eprintln!(
            "merge-manager left archived chat {identity}'s worktree in asset repository {}: {}",
            failure.repository, failure.error
        );
    }
    Ok(())
}
