//! Publish canonical source independently of integration, validation and pause,
//! while the person's **Push landed work to origin** setting is on and
//! SeedDesk's `origin` is not the official SeedDesk repository.
use super::*;
use seeddesk_workflow::origin_push::{is_official_seeddesk_repository, pushes_landed_work};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SeedDeskPush {
    Off,
    /// `origin` is the official SeedDesk repository, which is never pushed.
    OfficialRepository,
    On,
}

/// The decision, read afresh each time: the setting from the Mutator
/// settings file, the address from the checkout's own Git configuration.
pub(super) fn seeddesk_push(shared: &Shared) -> SeedDeskPush {
    if !pushes_landed_work(&shared.paths.shared_state_directory) {
        return SeedDeskPush::Off;
    }
    if origin_is_official(&shared.paths.repository_root) {
        return SeedDeskPush::OfficialRepository;
    }
    SeedDeskPush::On
}

/// Query git directly so insteadOf/pushInsteadOf rules apply; unreadable remotes fail closed as
/// official.
fn origin_is_official(root: &Path) -> bool {
    origin_is_official_through(repositories::network_git(root, root))
}

pub(super) fn origin_is_official_through(mut git: Command) -> bool {
    git.args(["remote", "get-url", "--push", "--all", "origin"]);
    match run_bounded_command(
        &mut git,
        GIT_TIMEOUT,
        MAX_GIT_OUTPUT_BYTES,
        "read where canonical work is pushed",
    ) {
        Ok(output) if output.status.success() => String::from_utf8_lossy(&output.stdout)
            .lines()
            .any(is_official_seeddesk_repository),
        Ok(_) | Err(_) => true,
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PushTip {
    branch: String,
    oid: String,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PushState {
    pushed: Option<PushTip>,
    failed: Option<(PushTip, u64)>,
}

impl PushState {
    pub(super) fn load(shared: &Shared) -> Result<Self> {
        let path = shared.paths.state_directory.join("canonical-push.json");
        #[allow(clippy::disallowed_methods)]
        // host-open: the manager's own state folder, which every sandbox hides
        let read = fs::read(&path);
        match read {
            Ok(bytes) => serde_json::from_slice(&bytes).context("read canonical push state"),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error).context("read canonical push state"),
        }
    }

    /// A failed SeedDesk push still releases asset-repo pushes so read-only SeedDesk clones do not
    /// wedge them.
    pub(super) fn releases(&self, root: &Path, required: &str) -> Result<bool> {
        for tip in [
            self.pushed.as_ref(),
            self.failed.as_ref().map(|(failed, _)| failed),
        ]
        .into_iter()
        .flatten()
        {
            if repositories::contains(root, Some(&tip.oid), Some(required))? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(super) fn push_with(
        &mut self,
        shared: &Shared,
        now: u64,
        mut run: impl FnMut(&Path, &[&str]) -> Result<GitOutput>,
    ) -> Result<()> {
        // Nothing is sent and nothing is recorded while the push is off, so
        // turning it on later pushes the tip canonical has then.
        if seeddesk_push(shared) != SeedDeskPush::On {
            return Ok(());
        }
        let root = &shared.paths.repository_root;
        let recorded_branch = shared.lock_state()?.persistent.canonical.branch.clone();
        let branch = match recorded_branch {
            Some(branch) => branch,
            // Startup can reach this worker before the first observation.
            None => git_stdout(root, ["symbolic-ref", "--quiet", "--short", "HEAD"])?,
        };
        let reference = format!("refs/heads/{branch}");
        let tip = PushTip {
            branch,
            oid: git_stdout(
                root,
                ["rev-parse", "--verify", &format!("{reference}^{{commit}}")],
            )?,
        };
        if self.pushed.as_ref() == Some(&tip)
            || self.failed.as_ref().is_some_and(|(failed, at)| {
                failed == &tip
                    && now.saturating_sub(*at)
                        < u64::try_from(PUSH_RETRY_INTERVAL.as_millis()).unwrap_or(u64::MAX)
            })
        {
            return Ok(());
        }
        // Push explicit OID instead of branch/HEAD so a concurrent commit cannot be misreported as
        // pushed; never force.
        let refspec = format!("{}:{reference}", tip.oid);
        let mut pushed = false;
        let output = run(
            root,
            &["push", "--porcelain", "--quiet", "origin", &refspec],
        );
        let message = match output {
            Ok(output) if output.status.success() => {
                self.pushed = Some(tip.clone());
                self.failed = None;
                pushed = true;
                format!(
                    "Pushed canonical branch {} at {} to origin.",
                    tip.branch, tip.oid
                )
            }
            output => {
                self.failed = Some((tip, now));
                let detail = match output {
                    Ok(output) => summarize_git_output(&output),
                    Err(error) => bounded(&format!("{error:#}")),
                };
                format!("Canonical work is saved locally but could not be pushed to origin. SeedDesk tries again in ten minutes or when canonical advances: {detail}")
            }
        };
        atomic_write_json(
            &shared.paths.state_directory.join("canonical-push.json"),
            self,
        )?;
        shared.record_event(ManagerEventKind::Diagnostic {
            message: bounded(&message),
        })?;
        if pushed {
            // Asset repository work held for this SeedDesk goes out now, not
            // at the next periodic reconciliation.
            shared.wake("SeedDesk's own work reached its remote")?;
        }
        Ok(())
    }
}

pub(super) fn push_loop(shared: Arc<Shared>) {
    let mut saved = None;
    let mut observed = None;
    let mut due = seeddesk_core::clock::behaviour();
    loop {
        let wait = (|| -> Result<bool> {
            let state = shared.lock_state()?;
            let (state, _) = seeddesk_wait::wait_condvar_until(
                &shared.changed,
                state,
                &|| {
                    let remaining =
                        due.saturating_duration_since(seeddesk_core::clock::behaviour());
                    (!remaining.is_zero()).then_some(remaining)
                },
                |state| {
                    state.shutdown
                        || observed.as_ref() != Some(&state.persistent.canonical)
                        || seeddesk_core::clock::behaviour() >= due
                },
            );
            observed = Some(state.persistent.canonical.clone());
            Ok(state.shutdown)
        })();
        if !matches!(wait, Ok(false)) {
            return;
        }
        let result = (|| -> Result<()> {
            if saved.is_none() {
                saved = Some(PushState::load(&shared)?);
            }
            saved.as_mut().expect("push state was loaded").push_with(
                &shared,
                unix_millis(),
                |root, arguments| {
                    let mut command = repositories::network_git(root, root);
                    command.args(arguments);
                    run_supervised_capture(
                        &shared,
                        &mut command,
                        NETWORK_GIT_TIMEOUT,
                        "push canonical source",
                    )
                },
            )
        })();
        if let Err(error) = result {
            eprintln!("Canonical work could not be pushed; retrying automatically: {error:#}");
            // A failed durable write must not become an in-memory proof.
            saved = None;
        }
        due = seeddesk_core::clock::behaviour() + RECONCILE_INTERVAL;
    }
}
