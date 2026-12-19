//! Each navigation gets its own [`AsyncWatcher`] and loop registration; leaving drops the facade so
//! an arm hung on unresponsive storage holds only a weak handle, retires on return, and cannot
//! block or leak into the next directory.
//! Retrying the same directory reuses its owner so pending arms are never duplicated or extra
//! threads spawned.

use std::io;
use std::path::{Path, PathBuf};

use seeddesk_app_file_browser::shell::calloop::{LoopHandle, RegistrationToken};
use seeddesk_app_file_browser::watch::{AsyncWatcher, WatchBatch, WatchStatus, Watched};

struct Owner {
    watcher: AsyncWatcher,
    token: RegistrationToken,
    watched: Option<Watched>,
}

pub(crate) struct Follower<D: 'static> {
    handle: LoopHandle<'static, D>,
    classifier: fn(&Path) -> bool,
    route: fn(&mut D, u64, WatchBatch),
    owner: Option<Owner>,
    /// The last directory a watch was wanted for, including one that could
    /// not be followed, so an inaccessible path is not retried every turn.
    target: PathBuf,
    /// Which navigation `target` is; a batch from an earlier one is ignored.
    generation: u64,
    /// Avoid repeating the same refusal every retry.
    failure_reported: bool,
}

impl<D: 'static> Follower<D> {
    /// Follow nothing yet. `classifier` is the exclusion policy each owner
    /// evaluates off the window thread.
    pub(crate) fn new(
        handle: LoopHandle<'static, D>,
        classifier: fn(&Path) -> bool,
        route: fn(&mut D, u64, WatchBatch),
    ) -> Self {
        Self {
            handle,
            classifier,
            route,
            owner: None,
            target: PathBuf::new(),
            generation: 0,
            failure_reported: false,
        }
    }

    /// `force` is the fallback timer's retry when nothing follows the open directory.
    /// `followable` is false only for non-directory views like Trash; all other eligibility checks
    /// belong to the owner.
    pub(crate) fn follow(&mut self, directory: &Path, followable: bool, force: bool) {
        if !force && self.target == directory {
            return;
        }
        if self.target != directory {
            self.leave();
            self.target = directory.to_owned();
            self.failure_reported = false;
            self.generation = self
                .generation
                .checked_add(1)
                .expect("directory watch generations exhausted");
        }
        if !followable {
            self.leave();
            return;
        }
        if self
            .owner
            .as_ref()
            .is_some_and(|owner| owner.watcher.stopped())
        {
            self.leave();
        }
        if self.owner.is_none() {
            match self.start() {
                Ok(owner) => self.owner = Some(owner),
                Err(error) => {
                    if !self.failure_reported {
                        eprintln!(
                            "file-explorer: cannot listen for directory changes; using \
                             periodic refresh: {error}"
                        );
                        self.failure_reported = true;
                    }
                    return;
                }
            }
        }
        let Some(owner) = self.owner.as_mut() else {
            return;
        };
        if let Some(watched) = owner.watched {
            if matches!(
                owner.watcher.status(watched),
                Some(WatchStatus::Pending | WatchStatus::Followed { .. })
            ) {
                return;
            }
            owner.watcher.forget(watched);
        }
        owner.watched = Some(owner.watcher.directory(self.generation, directory));
    }

    fn start(&self) -> io::Result<Owner> {
        let watcher = AsyncWatcher::with_classifier(self.classifier)?;
        let generation = self.generation;
        let route = self.route;
        let token = watcher.on_loop(&self.handle, move |batch, data: &mut D| {
            route(data, generation, batch);
        })?;
        Ok(Owner {
            watcher,
            token,
            watched: None,
        })
    }

    /// Stop hearing from the current owner and drop it. Its thread, if one
    /// is still inside a call, ends once that call returns.
    fn leave(&mut self) {
        if let Some(owner) = self.owner.take() {
            self.handle.remove(owner.token);
        }
    }

    pub(crate) fn active(&self, directory: &Path) -> bool {
        self.target == directory
            && self.owner.as_ref().is_some_and(|owner| {
                owner
                    .watched
                    .is_some_and(|watched| owner.watcher.follows(watched))
            })
    }

    /// What one batch from the owner of navigation `generation` means while
    /// the window shows `directory`: whether it must be read again. A
    /// matching arm closes the follow-before-read gap with one reload.
    pub(crate) fn changed(
        &mut self,
        generation: u64,
        batch: &WatchBatch,
        directory: &Path,
    ) -> bool {
        if generation != self.generation || self.target != directory {
            return false;
        }
        let Some(owner) = self.owner.as_ref() else {
            return false;
        };
        let Some(watched) = owner.watched else {
            return false;
        };
        let mut reload = batch.changes.iter().any(|change| change.watched == watched);
        for ack in &batch.armed {
            if ack.watched != watched || ack.generation != generation || ack.path != self.target {
                continue;
            }
            match &ack.status {
                WatchStatus::Followed { .. } => {
                    self.failure_reported = false;
                    reload = true;
                }
                WatchStatus::Unfollowed(error) if !self.failure_reported => {
                    eprintln!(
                        "file-explorer: cannot watch the open directory; using periodic \
                         refresh: {error}"
                    );
                    self.failure_reported = true;
                }
                _ => {}
            }
        }
        if owner.watcher.stopped() {
            eprintln!("file-explorer: directory notifications stopped; using periodic refresh");
            self.leave();
        }
        reload
    }
}

impl<D: 'static> Drop for Follower<D> {
    fn drop(&mut self) {
        self.leave();
    }
}

#[cfg(test)]
#[path = "directory_follow_tests.rs"]
mod tests;
