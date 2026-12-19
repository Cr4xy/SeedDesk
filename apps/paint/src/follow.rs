//! `AsyncWatcher` runs on its own thread so watch registration, rearming, and teardown never block
//! the window on storage.
//! `Follower` tracks the active path and generation, turning watcher output into `Changed` or
//! `Trouble`.

use seeddesk_app_storage::watch::{AsyncWatcher, WatchStatus, Watched};
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Heard {
    /// The file was written, replaced, removed or made again: read it again.
    Changed {
        generation: u64,
    },
    Trouble {
        generation: u64,
        reason: String,
    },
}

pub struct Follower {
    watcher: AsyncWatcher,
    followed: Option<(Watched, u64)>,
}

impl Follower {
    /// Prepare the shared watcher; its owner starts with the first file.
    pub fn start() -> std::io::Result<Self> {
        Ok(Self::with(AsyncWatcher::new()?))
    }

    fn with(watcher: AsyncWatcher) -> Self {
        Self {
            watcher,
            followed: None,
        }
    }

    pub fn wake<D: 'static>(
        &self,
        handle: &seeddesk_app_window::shell::calloop::LoopHandle<'static, D>,
    ) -> std::io::Result<()> {
        use seeddesk_app_window::shell::calloop::generic::Generic;
        use seeddesk_app_window::shell::calloop::{Interest, Mode, PostAction};
        // The descriptor stays readable until the turn that follows reads
        // what was published; waking is all the source does.
        handle
            .insert_source(
                Generic::new(self.watcher.clone(), Interest::READ, Mode::Level),
                |_, _, _| Ok(PostAction::Continue),
            )
            .map(|_| ())
            .map_err(|error| std::io::Error::other(error.error))
    }

    pub fn follow(&mut self, path: Option<PathBuf>, generation: u64) {
        if let Some((watched, _)) = self.followed.take() {
            self.watcher.forget(watched);
        }
        self.followed = path.map(|path| (self.watcher.file(generation, path), generation));
    }

    /// Drains watcher events, coalescing bursts into one `Changed` per poll.
    /// Watch start also signals a re-read so writes between initial read and watch arming are never
    /// missed.
    pub fn heard(&self) -> Vec<Heard> {
        let batch = self.watcher.changes();
        let Some((watched, generation)) = self.followed else {
            return Vec::new();
        };
        let mut heard = Vec::new();
        let mut changed = batch.changes.iter().any(|change| change.watched == watched);
        for ack in batch.armed {
            if ack.watched != watched || ack.generation != generation {
                continue;
            }
            let reason = match ack.status {
                WatchStatus::Followed { .. } => {
                    changed = true;
                    continue;
                }
                WatchStatus::Pending => continue,
                WatchStatus::Unfollowed(reason) => reason,
                WatchStatus::Excluded => {
                    crate::messages::text("Files in this place are not followed for changes.")
                        .to_owned()
                }
            };
            heard.push(Heard::Trouble { generation, reason });
        }
        if changed {
            heard.push(Heard::Changed { generation });
        }
        heard
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_app_storage::test_support::Directory;
    use seeddesk_wait::{self as wait, Forever, Interest};

    fn heard_once_published(follower: &Follower) -> Vec<Heard> {
        assert!(wait::ready(&follower.watcher, Interest::Readable, &Forever).unwrap());
        follower.heard()
    }

    #[test]
    fn starting_to_follow_is_a_reason_to_read_again_and_refusal_is_said() {
        let scratch = Directory::new("paint-follow");
        let mut follower = Follower::with(AsyncWatcher::with_classifier(|_| false).unwrap());
        follower.follow(Some(scratch.path.join("picture.png")), 7);
        assert_eq!(
            heard_once_published(&follower),
            [Heard::Changed { generation: 7 }]
        );
        let mut refused = Follower::with(AsyncWatcher::with_classifier(|_| true).unwrap());
        refused.follow(Some(scratch.path.join("picture.png")), 3);
        assert!(matches!(
            heard_once_published(&refused).as_slice(),
            [Heard::Trouble { generation: 3, .. }]
        ));
        refused.follow(None, 4);
        assert!(refused.heard().is_empty());
    }
}
