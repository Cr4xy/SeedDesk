//! Which SeedDesk build each installed asset repository app is made for, as
//! the broker needs to know it before it starts the app's background half.
//!
//! An app built against an older SeedDesk may not run on a newer one. After
//! SeedDesk starts into another build, the broker therefore holds every asset
//! repository app's background half until the guardian confirms that the
//! app's installed build is made for that SeedDesk build: built against it,
//! or against a later one. The builder rebuilds every repository against
//! canonical SeedDesk when canonical moves, so the confirmation follows the
//! rebuild's handover, and a build whose key a rebuild did not change is
//! confirmed as it stands. A rebuild that failed is reported too, so the
//! broker tells the person once instead of starting a build that cannot run.
//!
//! Each handover leaves a record beside the repository's installation record
//! ([`MadeFor`]): the SeedDesk commit it was built against, and which apps
//! built in it, with their build-input keys, and which failed. Every keeper
//! pass and every handover asks the broker which build it runs and confirms
//! what the records say is made for it ([`Installer::confirm_made_for`]).

use super::*;
use crate::gate::build_id_commit;
use serde::{Deserialize, Serialize};

/// The record's file, in the repository's installation directory, which
/// forgetting the repository removes with everything else of it.
const MADE_FOR_FILE: &str = "made-for.json";
/// Raised whenever [`MadeFor`]'s shape changes. A record of another schema
/// is read as none.
const MADE_FOR_SCHEMA: u32 = 1;
/// The most bytes read back of a record: an ID and a key per app.
const MAX_MADE_FOR_BYTES: u64 = 64 * 1024;

/// What one repository's last handover was built against, and which of its
/// apps built in it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MadeFor {
    schema: u32,
    pub(super) seeddesk: String,
    /// Each app that built, by ID, with its build-input key.
    pub(super) built: BTreeMap<String, String>,
    /// Each app whose build failed: the build installed before stays.
    pub(super) failed: BTreeSet<String>,
}

impl MadeFor {
    /// Compute what `build` was made for (`None` if no SeedDesk commit is named); a whole-repo
    /// failure marks every `installed` app as failed.
    pub(super) fn of(
        build: &RepositoryBuild,
        checked: &Checked,
        installed: impl IntoIterator<Item = String>,
    ) -> Option<Self> {
        if build.seeddesk.is_empty() {
            return None;
        }
        let (built, failed) = match (&build.outcome, checked) {
            (BuildOutcome::Applications { applications, .. }, Checked::Applications { .. }) => (
                applications
                    .iter()
                    .filter_map(|(id, app)| match app {
                        AppBuild::Built { build_inputs, .. } => {
                            Some((id.clone(), build_inputs.clone()))
                        }
                        AppBuild::Failed(_) => None,
                    })
                    .collect(),
                applications
                    .iter()
                    .filter(|(_, app)| matches!(app, AppBuild::Failed(_)))
                    .map(|(id, _)| id.clone())
                    .collect(),
            ),
            _ => (BTreeMap::new(), installed.into_iter().collect()),
        };
        Some(Self {
            schema: MADE_FOR_SCHEMA,
            seeddesk: build.seeddesk.clone(),
            built,
            failed,
        })
    }
}

pub(super) fn write(
    locations: &Locations,
    name: &RepositoryName,
    made_for: &MadeFor,
) -> io::Result<()> {
    let encoded = serde_json::to_vec(made_for).map_err(io::Error::other)?;
    seeddesk_atomic_file::write(
        locations.installation_directory(name).join(MADE_FOR_FILE),
        &encoded,
    )
}

pub(super) fn read(locations: &Locations, name: &RepositoryName) -> Option<MadeFor> {
    let path = locations.installation_directory(name).join(MADE_FOR_FILE);
    let file = fs::File::open(&path).ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_MADE_FOR_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_MADE_FOR_BYTES {
        return None;
    }
    serde_json::from_slice::<MadeFor>(&bytes)
        .ok()
        .filter(|made_for| made_for.schema == MADE_FOR_SCHEMA)
}

impl Installer<'_> {
    /// Report to the broker which installed builds match its running SeedDesk build and which
    /// rebuilds failed; ignores unreachable or older brokers (which lack confirmations) so the next
    /// pass retries.
    pub(super) fn confirm_made_for(&self) {
        let Ok(listed) = configuration::read(self.locations) else {
            return;
        };
        let running = match self.layer.running_build() {
            Ok(running) => running,
            Err(refusal) => {
                log(format!(
                    "asset_repositories_builds_unconfirmed reason={}",
                    own_text(refusal.detail())
                ));
                return;
            }
        };
        let mut confirmation = BuildConfirmation {
            seeddesk: running.clone(),
            ..BuildConfirmation::default()
        };
        for entry in &listed.repositories {
            let Some(made_for) = read(self.locations, &entry.name)
                .or_else(|| self.made_for_before_it_was_recorded(&entry.name))
            else {
                continue;
            };
            if !self.made_for_running(&made_for.seeddesk, &running) {
                // A rebuild against canonical follows: the builder rebuilds
                // every repository whose last build canonical moved past.
                continue;
            }
            confirmation.current.extend(made_for.built);
            confirmation.failed.extend(made_for.failed);
        }
        if confirmation.current.is_empty() && confirmation.failed.is_empty() {
            return;
        }
        if let Err(refusal) = self.layer.confirm(&confirmation) {
            log(format!(
                "asset_repositories_builds_unconfirmed seeddesk={running} reason={}",
                own_text(refusal.detail())
            ));
        }
    }

    /// Return true if `seeddesk` equals or descends from `running`'s commit; an unrecorded running
    /// build (e.g. local checkout) is judged against canonical's commit instead.
    fn made_for_running(&self, seeddesk: &str, running: &str) -> bool {
        let running = build_id_commit(running);
        if running == Some(seeddesk) {
            return true;
        }
        let Some(canonical) = self.seeddesk else {
            return false;
        };
        let holds = running.map(|running| {
            crate::checkout_git_status(
                canonical,
                &["merge-base", "--is-ancestor", running, seeddesk],
                "check whether an asset repository build is made for the running SeedDesk",
            )
        });
        match holds {
            Some(Ok(holds)) => holds,
            None | Some(Err(_)) => crate::checkout_git_stdout(
                canonical,
                &["rev-parse", "--verify", "HEAD^{commit}"],
                "read canonical's committed HEAD for the asset repository installer",
            )
            .is_ok_and(|head| head.trim() == seeddesk),
        }
    }

    /// Fallback for handovers predating `MadeFor`: read the builder's `last_handover` only when it
    /// installed every app, otherwise await the next handover since partial failures cannot be
    /// attributed.
    fn made_for_before_it_was_recorded(&self, name: &RepositoryName) -> Option<MadeFor> {
        let canonical = self.seeddesk?;
        let (_, common) = crate::resolve_canonical_repository(canonical).ok()?;
        let handed_over = super::super::builder::last_handover(&common, name)?;
        if !handed_over.installed {
            return None;
        }
        let recorded = installation::read(self.locations, name).ok()??;
        Some(MadeFor {
            schema: MADE_FOR_SCHEMA,
            seeddesk: handed_over.seeddesk,
            built: recorded
                .applications
                .into_iter()
                .filter_map(|(id, app)| {
                    let inputs = app.build_inputs?;
                    (app.installed_inputs.as_ref() == Some(&inputs)).then_some((id, inputs))
                })
                .collect(),
            failed: BTreeSet::new(),
        })
    }
}
