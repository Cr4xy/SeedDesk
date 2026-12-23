//! `AsyncWatcher` runs on its own thread so watch registration, rearming, and teardown never block
//! the window on storage.
//! `Follower` tracks the active path and generation, turning watcher output into `Changed` or
//! `Trouble`.

use seeddesk_app_storage::watch::{AsyncWatcher, WatchBatch, WatchStatus, Watched, What};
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
        // Asked after the batch was taken: a watcher that stopped says so in
        // both, and one that stops later publishes another batch.
        let status = self.watcher.status(watched);
        Self::read(batch, watched, generation, status)
    }

    fn read(
        batch: WatchBatch,
        watched: Watched,
        generation: u64,
        status: Option<WatchStatus>,
    ) -> Vec<Heard> {
        let mut heard = Vec::new();
        let mut changed = false;
        let mut overflowed = false;
        for change in batch.changes {
            if change.watched == watched {
                overflowed |= change.what == What::Overflowed;
                changed = true;
            }
        }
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
        // Being told to read again is also how a watcher that followed the file
        // and then stopped says its last: nothing more will be heard of it.
        if let (true, Some(WatchStatus::Unfollowed(reason))) = (overflowed, status) {
            if heard.is_empty() {
                heard.push(Heard::Trouble { generation, reason });
            }
            return heard;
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

    #[test]
    fn a_watcher_that_stops_after_following_is_trouble_and_not_a_change() {
        use seeddesk_app_storage::watch::{ArmAck, Change};
        let watcher = AsyncWatcher::with_classifier(|_| false).unwrap();
        let watched = watcher.file(5, "/pictures/shared.png");
        let overflowed = |armed| WatchBatch {
            armed,
            changes: vec![Change {
                watched,
                what: What::Overflowed,
            }],
        };
        let stopped = WatchStatus::Unfollowed("file notifications stopped".into());
        let trouble = [Heard::Trouble {
            generation: 5,
            reason: "file notifications stopped".into(),
        }];
        let read =
            |batch, status: &WatchStatus| Follower::read(batch, watched, 5, Some(status.clone()));
        assert_eq!(read(overflowed(Vec::new()), &stopped), trouble);
        // One that never began says it once, though both halves tell of it.
        let refused = ArmAck {
            watched,
            generation: 5,
            path: "/pictures/shared.png".into(),
            status: stopped.clone(),
        };
        assert_eq!(read(overflowed(vec![refused]), &stopped), trouble);
        // A burst too long to list, from a watcher still going, is a change.
        assert_eq!(
            read(
                overflowed(Vec::new()),
                &WatchStatus::Followed { present: true }
            ),
            [Heard::Changed { generation: 5 }]
        );
    }
}
