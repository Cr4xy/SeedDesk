//! Read the Flake Gate's bounded projection, and hand a person's sign-off to
//! `SDScheduler`.
//!
//! The runner (`scripts/flake_gate.py`) writes the projection into the chat's
//! worktree. What establishes a flake proof is `SDScheduler`'s alone: one line
//! of `proofs_flake.txt`, beside its job proofs, per passing run of a flake
//! key, five of which prove it; a failed run deletes every line of its key. A
//! row's fingerprint is its flake key, so the panel asks `SDScheduler`
//! (`flake-status`) how many runs each row holds rather than believing a
//! projection an agent can write.
//!
//! A sign-off asks `SDScheduler`, through its host-only admin socket, to
//! record the passing runs a key still lacks; a sign-off of one pass records
//! one passing run of every key it names. Nothing records that a person
//! signed off. `SDScheduler` is the file's only writer, so without its admin
//! socket nothing is signed off.
//!
//! A proof takes `FLAKE_REQUIRED_RUNS` passing runs, the number `SDScheduler`
//! fixes itself; the panel never takes the number from the projection.

use crate::{
    ChatWorkspace, FlakeCheckStanding, FlakeCheckWire, FlakeGateWire, FlakeSignOffScope,
    FlakeSignOffTarget,
};
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use std::{collections::BTreeMap, fs, io::Read, path::Path, time::Duration};

const MAX_FLAKE_DOCUMENT: u64 = 32 * 1024 * 1024;
/// The Flake Gate's state, in `.artifacts/flake-gate` of the worktree.
const FLAKE_STATE: &str = "state.json";
/// Passing runs that make one flake proof: `SDScheduler`'s
/// `ProofStore::flakeRequiredRuns` and `scripts/gate_plan.py`'s
/// `FLAKE_REQUIRED_RUNS`. A writable projection never changes it.
const FLAKE_REQUIRED_RUNS: u32 = 5;
/// How long the panel waits for `SDScheduler` to say how many runs its rows
/// hold. It asks again on its next look, so a slow answer only leaves the
/// rows owed for that look.
const FLAKE_STATUS_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Deserialize)]
pub struct FlakeProjection {
    pub head: String,
    /// The commit `head` was compared with when its rows were planned: the
    /// gate's base, `scripts/gate_plan.py`'s `resolve_base`. `None` in a
    /// projection written before the Flake Gate recorded it.
    #[serde(default)]
    pub base: Option<String>,
    #[serde(default)]
    pub asset_bases: BTreeMap<String, Option<String>>,
    #[serde(default)]
    pub attempt: String,
    #[serde(default)]
    pub operation: String,
    #[serde(flatten)]
    pub gate: FlakeGateWire,
}

impl FlakeProjection {
    /// Whether these are the Flake Gate runs a chat's make check makes
    /// itself, in the attempt `attempt`, after Mutator merged canonical into
    /// it mid-gate (`scripts/flake_gate.py`, `ensure_after_merge`).
    #[must_use]
    pub fn runs_inside_gate(&self, attempt: &str) -> bool {
        self.operation == "gate" && !attempt.is_empty() && self.attempt == attempt
    }
}

/// The Flake Gate's state in `worktree`, `None` while it wrote none. The
/// chat's sandboxes write the worktree, so the file is opened through held
/// folders: a link there is refused, and a pipe is never waited on.
fn read_flake_state<T: serde::de::DeserializeOwned>(worktree: &Path) -> Result<Option<T>> {
    match fs::symlink_metadata(worktree) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        _ => {}
    }
    let mut directory = crate::HeldDirectory::open(worktree, "chat worktree")?;
    // gate-output: the chat host reads the state through held folders, which refuse links and never wait
    for component in [".artifacts", "flake-gate"] {
        if directory.entry(component)?.is_none() {
            return Ok(None);
        }
        directory = directory.child(component, crate::Create::Never)?;
    }
    let Some(file) = directory.open_regular_if_present(FLAKE_STATE, MAX_FLAKE_DOCUMENT)? else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    file.take(MAX_FLAKE_DOCUMENT + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_FLAKE_DOCUMENT,
        "Flake Gate record exceeds its bound"
    );
    Ok(Some(serde_json::from_slice(&bytes)?))
}

fn is_flake_key(key: &str) -> bool {
    key.len() == 64
        && key
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn held_passes(workspace: &ChatWorkspace, keys: &[String]) -> Option<BTreeMap<String, u32>> {
    if keys.is_empty() {
        return Some(BTreeMap::new());
    }
    let shared = crate::shared_seeddesk_state_directory(&workspace.common_git_directory).ok()?;
    let socket = seeddesk_workflow::sdscheduler_ipc::socket_path(&shared);
    seeddesk_workflow::sdscheduler_ipc::flake_passes(&socket, keys, FLAKE_STATUS_TIMEOUT).ok()
}

/// Only `SDScheduler`'s held count establishes a row (`None` leaves it unestablished); never trust
/// a writable projection's pass claims. A projection-failed row stays failed until a new run
/// passes.
fn apply_held_passes(check: &mut FlakeCheckWire, held: Option<u32>) {
    if check.standing.established() {
        check.standing = FlakeCheckStanding::Outstanding;
    }
    check.passed_runs = 0;
    let Some(held) = held.filter(|held| *held > 0) else {
        return;
    };
    check.passed_runs = held.min(FLAKE_REQUIRED_RUNS);
    check.standing = if held >= FLAKE_REQUIRED_RUNS {
        FlakeCheckStanding::Repeated
    } else {
        FlakeCheckStanding::Outstanding
    };
}

/// How long the host lets `SDScheduler` plan a chat's Flake Gate again. The
/// plan runs on a thread of its own, never on the host's loop, and the Flake
/// Gate's own client (`scripts/sdscheduler_client.py`) allows as long.
const FLAKE_PLAN_TIMEOUT: Duration = Duration::from_secs(120);

/// Queries `SDScheduler`'s `flake-plan` (matching `scripts/flake_gate.py`, including asset
/// repositories) for `head` vs `base`, returning each required flake key and whether 5 passing runs
/// are already held.
pub fn plan_flake_keys(
    workspace: &ChatWorkspace,
    head: &str,
    base: &str,
) -> Result<BTreeMap<String, bool>> {
    let assets = workspace
        .asset_repository_host_input()?
        .map(|input| input.repositories)
        .unwrap_or_default()
        .iter()
        .map(serde_json::to_value)
        .collect::<serde_json::Result<Vec<_>>>()?;
    let worktree = fs::canonicalize(&workspace.path)
        .with_context(|| format!("resolve the chat's worktree {}", workspace.path.display()))?;
    let shared = crate::shared_seeddesk_state_directory(&workspace.common_git_directory)?;
    let socket = seeddesk_workflow::sdscheduler_ipc::socket_path(&shared);
    let reply = seeddesk_workflow::sdscheduler_ipc::ask(
        &socket,
        &serde_json::json!({
            "command": "flake-plan",
            "worktree": worktree,
            "base": base,
            "assets": assets,
        }),
        FLAKE_PLAN_TIMEOUT,
    )?;
    flake_plan_keys(&reply, head)
}

fn flake_plan_keys(reply: &serde_json::Value, head: &str) -> Result<BTreeMap<String, bool>> {
    ensure!(
        reply.get("head").and_then(serde_json::Value::as_str) == Some(head),
        "the checkout moved while SDScheduler planned its Flake Gate"
    );
    reply
        .get("entries")
        .and_then(serde_json::Value::as_array)
        .context("SDScheduler's flake-plan reply names no entries")?
        .iter()
        .map(|entry| {
            let key = entry
                .get("key")
                .and_then(serde_json::Value::as_str)
                .filter(|key| is_flake_key(key))
                .context("SDScheduler's flake-plan reply names an entry without a flake key")?;
            let established = entry
                .get("established")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            Ok((key.to_owned(), established))
        })
        .collect()
}

pub fn read_flake_projection(workspace: &ChatWorkspace) -> Result<Option<FlakeProjection>> {
    read_flake_projection_with(workspace, |keys| held_passes(workspace, keys))
}

fn read_flake_projection_with(
    workspace: &ChatWorkspace,
    held: impl FnOnce(&[String]) -> Option<BTreeMap<String, u32>>,
) -> Result<Option<FlakeProjection>> {
    let Some(mut projection) = read_flake_state::<FlakeProjection>(&workspace.path)? else {
        return Ok(None);
    };
    ensure!(
        projection.gate.checks.len() <= 512,
        "Flake Gate selected too many tests"
    );
    // The schedule's length is SDScheduler's, never the writable projection's.
    projection.gate.required_repetitions = FLAKE_REQUIRED_RUNS;
    let keys: Vec<String> = projection
        .gate
        .checks
        .iter()
        .map(|check| check.fingerprint.clone())
        .filter(|key| is_flake_key(key))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    let passes = held(&keys);
    for check in &mut projection.gate.checks {
        let count = passes
            .as_ref()
            .and_then(|passes| passes.get(&check.fingerprint).copied());
        apply_held_passes(check, count);
    }
    if projection.gate.omitted == 0 {
        if let Some(running) = projection.gate.running.as_mut() {
            running.tests_total = projection.gate.checks.len() as u32;
            running.tests_done = projection
                .gate
                .checks
                .iter()
                .filter(|check| check.standing.established())
                .count() as u32;
            running.failures = projection
                .gate
                .checks
                .iter()
                .filter(|check| matches!(check.standing, FlakeCheckStanding::Failed { .. }))
                .count() as u32;
        }
    }
    Ok(Some(projection))
}

pub fn record_flake_sign_off(
    workspace: &ChatWorkspace,
    targets: &[FlakeSignOffTarget],
    scope: FlakeSignOffScope,
) -> Result<()> {
    let held = |keys: &[String]| held_passes(workspace, keys);
    record_flake_sign_off_with(workspace, targets, held, |keys| {
        let shared = crate::shared_seeddesk_state_directory(&workspace.common_git_directory)?;
        let admin_socket = seeddesk_workflow::sdscheduler_ipc::existing_admin_socket(&shared)
            .context(
                "Nothing was signed off: SDScheduler, which records every Flake Gate run, is not running. Sign off again once it runs.",
            )?;
        for key in keys {
            match scope {
                FlakeSignOffScope::OnePass => {
                    seeddesk_workflow::sdscheduler_ipc::sign_off_flake_run(
                        &admin_socket,
                        key,
                        seeddesk_workflow::sdscheduler_ipc::DEFAULT_TIMEOUT,
                    )
                    .context("record a flake run sign-off through SDScheduler's admin socket")?
                }
                FlakeSignOffScope::Tests => seeddesk_workflow::sdscheduler_ipc::sign_off_flake(
                    &admin_socket,
                    key,
                    seeddesk_workflow::sdscheduler_ipc::DEFAULT_TIMEOUT,
                )
                .context("record a flake proof sign-off through SDScheduler's admin socket")?,
            };
        }
        Ok(())
    })
}

/// Check that the card's tests are still the ones the projection of the
/// clean checkout owes, as `held` counts their runs, then hand their flake
/// keys to `sign`.
fn record_flake_sign_off_with(
    workspace: &ChatWorkspace,
    targets: &[FlakeSignOffTarget],
    held: impl FnOnce(&[String]) -> Option<BTreeMap<String, u32>>,
    sign: impl FnOnce(&[&str]) -> Result<()>,
) -> Result<()> {
    ensure!(
        !targets.is_empty() && targets.len() <= 512,
        "A sign-off must name the tests it settles"
    );
    let assessment = workspace.inspect()?;
    let projection = read_flake_projection_with(workspace, held)?
        .context("Run make flake-gate-info to refresh these tests first")?;
    ensure!(
        !assessment.dirty && assessment.head_oid == projection.head,
        "Nothing was signed off: the checkout changed. Refresh the Flake Gate before signing off."
    );
    let rows = targets
        .iter()
        .map(|target| {
            projection.gate.checks.iter().find(|check| {
                check.identity == target.identity
                    && check.fingerprint == target.fingerprint
                    && check.standing.can_be_signed_off()
            })
        })
        .collect::<Option<Vec<_>>>()
        .context("Nothing was signed off: these tests changed while the card was open. Open the Flake Gate panel again.")?;
    ensure!(
        rows.iter().all(|row| is_flake_key(&row.fingerprint)),
        "Nothing was signed off: the Flake Gate projection names no flake key for every selected test. Refresh the Flake Gate first."
    );
    let keys: Vec<&str> = rows.iter().map(|row| row.fingerprint.as_str()).collect();
    sign(&keys)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;
    use serde_json::json;

    fn job_projection(workspace: &ChatWorkspace, key: &str, standing: serde_json::Value) {
        let path = workspace.path.join(".artifacts/flake-gate/state.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(
            path,
            serde_json::to_vec(&json!({
                "head": workspace.inspect().unwrap().head_oid,
                "required_repetitions": 1,
                "checks": [{ "identity": "tests-alpha:tests/vm/test_alpha.py",
                    "name": "tests/vm/test_alpha.py", "tier": "tests-job", "container": "tests-alpha",
                    "fingerprint": key, "standing": standing, "passed_runs": 4,
                    "job": "tests-alpha", "path": "tests/vm/test_alpha.py" }],
            }))
            .unwrap(),
        )
        .unwrap();
    }

    fn holding(
        key: &str,
        count: u32,
    ) -> impl FnOnce(&[String]) -> Option<BTreeMap<String, u32>> + '_ {
        move |keys: &[String]| {
            assert_eq!(keys, [key.to_owned()], "the panel asks for every row's key");
            Some(BTreeMap::from([(key.to_owned(), count)]))
        }
    }

    fn target(key: &str) -> FlakeSignOffTarget {
        FlakeSignOffTarget {
            name: "tests/vm/test_alpha.py".into(),
            identity: "tests-alpha:tests/vm/test_alpha.py".into(),
            fingerprint: key.to_owned(),
        }
    }

    /// Five passing runs `SDScheduler` holds establish the row; fewer say how
    /// many it has. A projection's own claims never count, nor its run count.
    #[test]
    fn the_panel_reads_each_rows_runs_from_sdscheduler() {
        let (_temporary, repository) = test_repository();
        let workspace = ChatWorkspace::create(&repository, 170).unwrap();
        let key = "d".repeat(64);
        job_projection(&workspace, &key, json!({"standing": "repeated"}));

        let gate = read_flake_projection_with(&workspace, holding(&key, 5))
            .unwrap()
            .unwrap()
            .gate;
        assert_eq!(gate.required_repetitions, FLAKE_REQUIRED_RUNS);
        assert_eq!(gate.checks[0].standing, FlakeCheckStanding::Repeated);
        assert_eq!(gate.checks[0].passed_runs, 5);
        assert!(!gate.required());

        let gate = read_flake_projection_with(&workspace, holding(&key, 3))
            .unwrap()
            .unwrap()
            .gate;
        assert_eq!(gate.checks[0].standing, FlakeCheckStanding::Outstanding);
        assert_eq!(gate.checks[0].passed_runs, 3);
        assert!(gate.required());

        let gate = read_flake_projection_with(&workspace, holding(&key, 0))
            .unwrap()
            .unwrap()
            .gate;
        assert_eq!(
            (&gate.checks[0].standing, gate.checks[0].passed_runs),
            (&FlakeCheckStanding::Outstanding, 0),
            "a writable projection cannot claim runs SDScheduler does not hold"
        );
    }

    /// When `SDScheduler` cannot be asked, every row is owed and no run is
    /// counted, whatever the projection says.
    #[test]
    fn rows_stay_owed_when_sdscheduler_cannot_be_asked() {
        let (_temporary, repository) = test_repository();
        let workspace = ChatWorkspace::create(&repository, 172).unwrap();
        job_projection(&workspace, &"7".repeat(64), json!({"standing": "repeated"}));
        let gate = read_flake_projection_with(&workspace, |_: &[String]| None)
            .unwrap()
            .unwrap()
            .gate;
        assert_eq!(gate.checks[0].standing, FlakeCheckStanding::Outstanding);
        assert_eq!(gate.checks[0].passed_runs, 0);
        assert!(gate.required());
    }

    /// The Flake Gate names a failed run and its log in the projection; a
    /// failure deleted the key's runs, so the row stays failed until a run
    /// passes again.
    #[test]
    fn a_failed_row_stays_failed_until_a_run_passes_again() {
        let (_temporary, repository) = test_repository();
        let workspace = ChatWorkspace::create(&repository, 173).unwrap();
        let key = "8".repeat(64);
        job_projection(
            &workspace,
            &key,
            json!({"standing": "failed", "attempted": 2, "passed": 1,
                "detail": "Its log is /tmp/run-2.log."}),
        );
        let gate = read_flake_projection_with(&workspace, holding(&key, 0))
            .unwrap()
            .unwrap()
            .gate;
        assert!(matches!(
            &gate.checks[0].standing,
            FlakeCheckStanding::Failed { attempted: 2, detail, .. } if detail == "Its log is /tmp/run-2.log."
        ));
        let gate = read_flake_projection_with(&workspace, holding(&key, 1))
            .unwrap()
            .unwrap()
            .gate;
        assert_eq!(gate.checks[0].standing, FlakeCheckStanding::Outstanding);
        assert_eq!(gate.checks[0].passed_runs, 1);
    }

    #[test]
    fn a_sign_off_is_version_specific_and_refuses_dirty_source() {
        let (_temporary, repository) = test_repository();
        let workspace = ChatWorkspace::create(&repository, 168).unwrap();
        let key = "a".repeat(64);
        job_projection(&workspace, &key, json!({"standing": "outstanding"}));
        let mut signed = Vec::new();
        record_flake_sign_off_with(
            &workspace,
            std::slice::from_ref(&target(&key)),
            holding(&key, 2),
            |keys| {
                signed.extend(keys.iter().map(|key| (*key).to_owned()));
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(signed, std::slice::from_ref(&key));

        // An established row offers no second decision.
        assert!(record_flake_sign_off_with(
            &workspace,
            std::slice::from_ref(&target(&key)),
            holding(&key, 5),
            |_| panic!("nothing is handed on"),
        )
        .is_err());

        // A card raised about other content signs off nothing.
        job_projection(
            &workspace,
            &"b".repeat(64),
            json!({"standing": "outstanding"}),
        );
        assert!(record_flake_sign_off_with(
            &workspace,
            &[target(&key)],
            |_: &[String]| None,
            |_| panic!("a stale card signs off nothing"),
        )
        .is_err());

        seeddesk_atomic_file::write(workspace.path.join("new-source.rs"), "fn changed() {}\n")
            .unwrap();
        assert!(record_flake_sign_off_with(
            &workspace,
            &[target(&"b".repeat(64))],
            |_: &[String]| None,
            |_| panic!("a dirty checkout signs off nothing"),
        )
        .is_err());
    }

    /// Only `SDScheduler` writes flake runs: without its admin socket a
    /// sign-off records nothing and says why.
    #[test]
    fn a_sign_off_without_sdscheduler_records_nothing() {
        let (_temporary, repository) = test_repository();
        let workspace = ChatWorkspace::create(&repository, 169).unwrap();
        let key = "c".repeat(64);
        job_projection(&workspace, &key, json!({"standing": "outstanding"}));
        let error = record_flake_sign_off(
            &workspace,
            std::slice::from_ref(&target(&key)),
            FlakeSignOffScope::Tests,
        )
        .unwrap_err();
        assert!(
            format!("{error:#}").contains("Nothing was signed off: SDScheduler"),
            "{error:#}"
        );
    }

    /// Verifies state reading requires a regular file under non-symlink directories, refuses FIFOs
    /// without blocking, and treats missing paths as `None`.
    #[test]
    fn the_flake_state_is_never_read_through_a_link_or_a_pipe() {
        let temporary = tempfile::tempdir().unwrap();
        let worktree = temporary.path().join("worktree");
        let state = worktree.join(".artifacts/flake-gate");
        fs::create_dir_all(&worktree).unwrap();
        assert!(read_flake_state::<serde_json::Value>(&worktree)
            .unwrap()
            .is_none());
        fs::create_dir_all(&state).unwrap();
        assert!(read_flake_state::<serde_json::Value>(&worktree)
            .unwrap()
            .is_none());

        let outside = temporary.path().join("outside");
        fs::create_dir(&outside).unwrap();
        seeddesk_atomic_file::write(outside.join(FLAKE_STATE), "{}").unwrap();
        std::os::unix::fs::symlink(outside.join(FLAKE_STATE), state.join(FLAKE_STATE)).unwrap();
        assert!(read_flake_state::<serde_json::Value>(&worktree).is_err());

        fs::remove_file(state.join(FLAKE_STATE)).unwrap();
        let pipe = std::ffi::CString::new(std::os::unix::ffi::OsStrExt::as_bytes(
            state.join(FLAKE_STATE).as_os_str(),
        ))
        .unwrap();
        assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
        assert!(read_flake_state::<serde_json::Value>(&worktree).is_err());

        fs::remove_dir_all(&state).unwrap();
        std::os::unix::fs::symlink(&outside, &state).unwrap();
        let error = read_flake_state::<serde_json::Value>(&worktree).unwrap_err();
        assert!(
            format!("{error:#}").contains(&format!("{} is in the way", state.display())),
            "{error:#}"
        );

        fs::remove_file(&state).unwrap();
        fs::create_dir(&state).unwrap();
        seeddesk_atomic_file::write(state.join(FLAKE_STATE), "{\"read\": true}").unwrap();
        assert_eq!(
            read_flake_state::<serde_json::Value>(&worktree).unwrap(),
            Some(json!({"read": true}))
        );
    }
}
