//! Each navigation gets its own [`AsyncWatcher`] and loop registration; leaving drops the facade so
//! an arm hung on unresponsive storage holds only a weak handle, retires on return, and cannot
//! block or leak into the next directory.
//! Retrying the same directory reuses its owner so pending arms are never duplicated or extra
//! threads spawned.
//!
//! The Trash is a view of several directories, so what is shown and the places followed for it are
//! named apart.

use std::io;
use std::path::{Path, PathBuf};

use seeddesk_app_file_browser::shell::calloop::{LoopHandle, RegistrationToken};
use seeddesk_app_file_browser::watch::{AsyncWatcher, WatchBatch, WatchStatus, Watched};

struct Owner {
    watcher: AsyncWatcher,
    token: RegistrationToken,
    watched: Vec<(PathBuf, Watched)>,
}

/// What one batch means for the window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Heard {
    /// Something in a followed place changed.
    pub changed: bool,
    /// Every place is now followed, so whatever was read before may have
    /// missed a change.
    pub followed: bool,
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

    /// Follow `places` for the view of `directory`, and say whether that view is a new one.
    /// `force` is the fallback's retry when nothing follows the open directory.
    /// Whether a place can be followed at all is for its owner to find out, off this thread.
    pub(crate) fn follow(
        &mut self,
        directory: &Path,
        places: impl FnOnce() -> Vec<PathBuf>,
        force: bool,
    ) -> bool {
        let new = self.target != directory;
        if !force && !new {
            return false;
        }
        if new {
            self.leave();
            self.target = directory.to_owned();
            self.failure_reported = false;
            self.generation = self
                .generation
                .checked_add(1)
                .expect("directory watch generations exhausted");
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
                    return new;
                }
            }
        }
        let Some(owner) = self.owner.as_mut() else {
            return new;
        };
        for place in places() {
            let held = owner.watched.iter().position(|(path, _)| *path == place);
            if let Some(held) = held {
                let (_, watched) = owner.watched[held];
                if matches!(
                    owner.watcher.status(watched),
                    Some(WatchStatus::Pending | WatchStatus::Followed { .. })
                ) {
                    continue;
                }
                owner.watcher.forget(watched);
                owner.watched.remove(held);
            }
            let watched = owner.watcher.directory(self.generation, &place);
            owner.watched.push((place, watched));
        }
        new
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
            watched: Vec::new(),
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
                !owner.watched.is_empty()
                    && owner
                        .watched
                        .iter()
                        .all(|(_, watched)| owner.watcher.follows(*watched))
            })
    }

    #[cfg(test)]
    pub(crate) fn watcher(&self) -> Option<AsyncWatcher> {
        self.owner.as_ref().map(|owner| owner.watcher.clone())
    }

    #[cfg(test)]
    pub(crate) fn places(&self) -> Vec<PathBuf> {
        let places = |owner: &Owner| owner.watched.iter().map(|(path, _)| path.clone()).collect();
        self.owner.as_ref().map_or_else(Vec::new, places)
    }

    /// Whether the owner is still finding out if it can follow what is shown.
    pub(crate) fn arming(&self) -> bool {
        self.owner.as_ref().is_some_and(|owner| {
            owner
                .watched
                .iter()
                .any(|(_, watched)| owner.watcher.status(*watched) == Some(WatchStatus::Pending))
        })
    }

    /// What one batch from the owner of navigation `generation` means while the window shows
    /// `directory`.
    pub(crate) fn heard(&mut self, generation: u64, batch: &WatchBatch, directory: &Path) -> Heard {
        if generation != self.generation || self.target != directory {
            return Heard::default();
        }
        let Some(owner) = self.owner.as_ref() else {
            return Heard::default();
        };
        let ours = |watched: Watched| owner.watched.iter().any(|(_, held)| *held == watched);
        let mut heard = Heard {
            changed: batch.changes.iter().any(|change| ours(change.watched)),
            followed: false,
        };
        for ack in &batch.armed {
            if !ours(ack.watched) || ack.generation != generation {
                continue;
            }
            match &ack.status {
                WatchStatus::Followed { .. } => {
                    self.failure_reported = false;
                    heard.followed = true;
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
        heard.followed &= self.active(directory);
        if self
            .owner
            .as_ref()
            .is_some_and(|owner| owner.watcher.stopped())
        {
            eprintln!("file-explorer: directory notifications stopped; using periodic refresh");
            self.leave();
        }
        heard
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
