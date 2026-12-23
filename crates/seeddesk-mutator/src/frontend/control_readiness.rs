//! Notifications for the shared controllers and for the open chat's branch,
//! without watching any worktree.
use super::*;
use smithay_client_toolkit::reexports::calloop::{generic::Generic, Interest, Mode, PostAction};

pub(super) struct ControlWatches {
    hunt: seeddesk_wait::Paths,
    /// What decides how far the base branch is ahead of the open chat's, and
    /// whether that chat left a build to adopt.
    workspace: seeddesk_wait::Paths,
    /// `workspace` could not follow the last change to its paths. Asking it
    /// for the same paths again would keep the broken subscription.
    workspace_lost: bool,
}

impl ControlWatches {
    pub(super) fn follow_workspace(&mut self, paths: Vec<PathBuf>) -> std::io::Result<()> {
        if self.workspace_lost {
            self.workspace.replace([])?;
        }
        self.workspace_lost = true;
        self.workspace.replace(paths)?;
        self.workspace_lost = false;
        Ok(())
    }
}

/// What the last observation of the open chat's branch was made from. A
/// change to any of it asks for another one, as a change to the watched refs
/// does.
#[derive(Debug, PartialEq, Eq)]
struct ObservedWorkspace {
    identity: String,
    worktree: PathBuf,
    branch: String,
    base_branch: String,
    archived: bool,
    dormant: bool,
}

impl ObservedWorkspace {
    fn of(entry: &ChatEntry) -> Self {
        Self {
            identity: entry.identity().to_owned(),
            worktree: entry.shared.worktree.clone(),
            branch: entry.shared.branch.clone(),
            base_branch: entry.shared.base_branch.clone(),
            archived: entry.chat.archived,
            dormant: entry.shared.liveness == SharedLiveness::Dormant,
        }
    }

    fn still_describes(&self, entry: &ChatEntry) -> bool {
        self.identity == entry.identity()
            && self.worktree == entry.shared.worktree
            && self.branch == entry.shared.branch
            && self.base_branch == entry.shared.base_branch
            && self.archived == entry.chat.archived
            && self.dormant == (entry.shared.liveness == SharedLiveness::Dormant)
    }
}

/// When the open chat's branch is next compared with its base.
#[derive(Default)]
pub(super) struct WorkspaceReadiness {
    observed: Option<ObservedWorkspace>,
    /// A watched ref or build proof changed, or the manager reported a
    /// landing, since the last observation started.
    pub(super) changed: bool,
    /// Set only while the last observation failed.
    retry: Option<Instant>,
    failures: u32,
    /// The refs the last observation read could not be watched, so nothing
    /// announces a change to them.
    pub(super) unwatched: bool,
    #[cfg(test)]
    pub(super) observations: usize,
}

impl WorkspaceReadiness {
    /// An observation of `entry` starts now.
    pub(super) fn begin(&mut self, entry: &ChatEntry) {
        if self
            .observed
            .as_ref()
            .is_none_or(|observed| observed.identity != entry.identity())
        {
            self.settled();
        }
        self.changed = false;
        self.observed = Some(ObservedWorkspace::of(entry));
        #[cfg(test)]
        {
            self.observations += 1;
        }
    }

    pub(super) fn settled(&mut self) {
        self.retry = None;
        self.failures = 0;
    }

    /// Look again after a pause that doubles while nothing improves.
    pub(super) fn failed(&mut self, now: Instant) {
        let pause = WORKSPACE_REFRESH_INTERVAL * (1 << self.failures.min(6));
        self.failures = self.failures.saturating_add(1);
        self.retry = Some(now + pause);
    }
}

impl Mutator {
    /// When the open chat's branch is to be compared with its base again, if
    /// anything asks for that: no earlier than a second after the last time,
    /// so a rebase moving a ref many times costs one comparison.
    pub(super) fn workspace_observation_due(&self) -> Option<Instant> {
        if self.workers.workspace_observation_pending.is_some()
            || !self.active_workspace_observation_available()
        {
            return None;
        }
        let entry = self.chats.get(self.active_chat?)?;
        let readiness = &self.readiness.workspace;
        let current = !readiness.changed
            && readiness
                .observed
                .as_ref()
                .is_some_and(|observed| observed.still_describes(entry));
        if current {
            readiness
                .retry
                .map(|retry| retry.max(self.next_workspace_refresh))
        } else {
            Some(self.next_workspace_refresh)
        }
    }

    /// Watch before the observation reads, so a change after the read is
    /// heard.
    pub(super) fn follow_active_workspace(&mut self, index: usize) -> std::io::Result<()> {
        let shared = &self.chats[index].shared;
        let mut paths = Vec::new();
        if let Some(common) = self.chat_store.shared_state_directory.parent() {
            let heads = common.join("refs/heads");
            paths.extend([
                common.join("HEAD"),
                common.join("packed-refs"),
                heads.join(&shared.branch),
                heads.join(&shared.base_branch),
            ]);
        }
        paths.extend(
            self.chat_store
                .build_proof_path(self.chats[index].identity())
                .ok(),
        );
        match self.readiness.controls.as_mut() {
            Some(controls) => controls.follow_workspace(paths),
            None => Ok(()),
        }
    }
}

pub(super) fn connect(
    event_loop: &EventLoop<'static, Mutator>,
    shared: &Path,
) -> Result<ControlWatches> {
    use std::os::fd::AsFd;
    let home = shared.join(crate::flake_hunt::HUNT_DIRECTORY);
    let watches = ControlWatches {
        hunt: seeddesk_wait::Paths::new([
            home.join("current/state.json"),
            home.join("current/supervisor.pid"),
            home.join("current/repair-model.json"),
            home.join("current/reports"),
            home.join("claims"),
        ])?,
        workspace: seeddesk_wait::Paths::new([])?,
        workspace_lost: false,
    };
    // The duplicate shares the readiness queue. Paths retains its fd when
    // rearming; both owners disappear with this frontend incarnation.
    let source = watches.hunt.as_fd().try_clone_to_owned()?;
    event_loop
        .handle()
        .insert_source(
            Generic::new(source, Interest::READ, Mode::Level),
            move |_, _, window| {
                let watches = window
                    .readiness
                    .controls
                    .as_mut()
                    .expect("assembled watches");
                if watches.hunt.take()? {
                    window.invalidate_hunt_input();
                }
                Ok(PostAction::Continue)
            },
        )
        .map_err(|error| anyhow::anyhow!("register controller readiness: {error}"))?;
    let source = watches.workspace.as_fd().try_clone_to_owned()?;
    event_loop
        .handle()
        .insert_source(
            Generic::new(source, Interest::READ, Mode::Level),
            move |_, _, window| {
                let watches = window
                    .readiness
                    .controls
                    .as_mut()
                    .expect("assembled watches");
                let moved = watches.workspace.take().unwrap_or_else(|_| {
                    // The observation asked for here subscribes anew.
                    watches.workspace_lost = true;
                    true
                });
                if moved {
                    window.readiness.workspace.changed = true;
                }
                Ok(PostAction::Continue)
            },
        )
        .map_err(|error| anyhow::anyhow!("register workspace readiness: {error}"))?;
    Ok(watches)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frontend::headless::HeadlessMutator;

    fn clear(window: &mut HeadlessMutator) {
        window.dispatch_notifications();
        window.mutator.readiness.hunt = false;
    }

    #[test]
    fn changing_the_hunt_subscribes_to_its_new_directory_without_watching_its_build() {
        seeddesk_test_seal::seal_test!();
        let mut window = HeadlessMutator::open();
        let home = window
            .mutator
            .chat_store
            .shared_state_directory
            .join("flake-hunt");
        for hunt in ["first", "second"] {
            let directory = home.join("hunts").join(hunt);
            std::fs::create_dir_all(&directory).unwrap();
            let link = home.join("next");
            std::os::unix::fs::symlink(Path::new("hunts").join(hunt), &link).unwrap();
            std::fs::rename(link, home.join("current")).unwrap();
            window.dispatch_notifications();
            assert!(window.mutator.readiness.hunt);
            clear(&mut window);
            seeddesk_atomic_file::write(directory.join("supervisor.log"), "noise").unwrap();
            window.dispatch_notifications();
            assert!(!window.mutator.readiness.hunt);
            seeddesk_atomic_file::write(directory.join("state.json"), b"{}").unwrap();
            window.dispatch_notifications();
            assert!(window.mutator.readiness.hunt);
            clear(&mut window);
        }
    }
}
