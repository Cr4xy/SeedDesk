//! Tracks Git status for the open folder (queried on enter, change, and focus via crate::git).
//! Only entries directly inside the open folder are marked; search results from other folders are
//! not.

use std::path::PathBuf;

use super::{allocate_listing_request, App, Request};
use crate::explorer_locale as ui;
use crate::files::Entry;
use crate::git::{Head, Mark, Marked, Operation, Reading};

impl App {
    /// Queries Git for the newly opened folder, replacing any untaken question.
    /// Trash, remote places, and projected devices are skipped so Git never reads over a network or
    /// external program.
    pub(crate) fn ask_git(&mut self) {
        self.git_request = Some(allocate_listing_request());
        self.refresh_git();
    }

    /// Re-queries Git on folder change or window focus (catching unfollowed subfolder edits and new
    /// git init).
    /// Reuses the existing question ID so an in-flight answer still counts.
    pub fn refresh_git(&mut self) {
        if self.searching() {
            return;
        }
        let Some(request) = self.git_request else {
            return;
        };
        let path = self.git_eligible().then(|| self.directory.clone());
        if path.is_none() {
            self.git = None;
        }
        self.git_question = Some(Request::Git { request, path });
    }

    pub fn take_git_question(&mut self) -> Option<Request> {
        self.git_question.take()
    }

    /// Decided from what the window already knows, without touching the
    /// disk; the lane itself passes over network and FUSE filesystems
    /// ([`crate::git::found`]).
    fn git_eligible(&self) -> bool {
        !self.in_trash() && !self.projected_root() && self.remote_place(&self.directory).is_none()
    }

    pub(super) fn git_read(
        &mut self,
        request: u64,
        path: PathBuf,
        reading: Option<Box<Reading>>,
    ) -> bool {
        if self.git_request != Some(request) || path != self.directory {
            return false;
        }
        let mut reading = reading.map(|reading| *reading);
        // Asked again about the same repository, the marks it already has
        // stand until Git answers, rather than every badge blinking out.
        if let (Some(new), Some(old)) = (reading.as_mut(), self.git.as_ref()) {
            if new.status.is_none() && !new.unread && new.work_tree == old.work_tree {
                new.status.clone_from(&old.status);
            }
        }
        if reading == self.git {
            return false;
        }
        self.git = reading;
        true
    }

    pub fn git(&self) -> Option<&Reading> {
        self.git.as_ref()
    }

    pub fn git_mark(&self, entry: &Entry) -> Option<Marked> {
        if self.searching() || entry.path.parent() != Some(self.directory.as_path()) {
            return None;
        }
        let status = self.git.as_ref()?.status.as_ref()?;
        status
            .marks
            .get(entry.path.file_name()?)
            .copied()
            // Git names only the folder when all of it is ignored or new.
            .or(status.whole.map(|mark| Marked {
                mark,
                inside: false,
            }))
    }

    pub fn git_entry_description(&self, entry: &Entry) -> Option<&'static str> {
        self.git_mark(entry)
            .map(|marked| ui::text(mark_key(marked)))
    }

    pub(crate) fn git_summary(&self) -> Option<String> {
        let reading = self.git.as_ref()?;
        if let Some(setting) = &reading.unknown_extension {
            return Some(ui::format(
                "git.unknown_extension",
                &[("setting", setting.as_str())],
            ));
        }
        let count = |key: &str, count: usize| {
            ui::plural(key, count, &[("count", &crate::regional::integer(count))])
        };
        let mut parts = vec![match &reading.head {
            Head::Branch(branch) => ui::format("git.branch", &[("branch", branch.as_str())]),
            Head::Detached(commit) => ui::format("git.detached", &[("commit", commit.as_str())]),
            Head::Unknown => ui::text("git.repository").to_owned(),
        }];
        if let Some(operation) = &reading.operation {
            parts.push(match operation {
                Operation::Merging => ui::text("git.merging").to_owned(),
                Operation::Rebasing {
                    step: Some((step, steps)),
                } => ui::format(
                    "git.rebasing.step",
                    &[
                        ("step", &crate::regional::integer(step)),
                        ("steps", &crate::regional::integer(steps)),
                    ],
                ),
                Operation::Rebasing { step: None } => ui::text("git.rebasing").to_owned(),
                Operation::CherryPicking => ui::text("git.cherry_picking").to_owned(),
                Operation::Reverting => ui::text("git.reverting").to_owned(),
                Operation::Bisecting => ui::text("git.bisecting").to_owned(),
            });
        }
        if let Some(status) = &reading.status {
            if let Some(upstream) = &status.upstream {
                if upstream.ahead > 0 {
                    parts.push(count("git.ahead", upstream.ahead as usize));
                }
                if upstream.behind > 0 {
                    parts.push(count("git.behind", upstream.behind as usize));
                }
            }
            let before = parts.len();
            for (number, key) in [
                (status.conflicted, "git.conflicted"),
                (status.changed, "git.changed"),
                (status.staged, "git.staged"),
                (status.new, "git.new"),
                (status.deleted, "git.deleted"),
            ] {
                if number > 0 {
                    parts.push(count(key, number));
                }
            }
            if let Some(mark) = status.whole {
                parts.truncate(before);
                parts.push(
                    ui::text(mark_key(Marked {
                        mark,
                        inside: false,
                    }))
                    .to_owned(),
                );
            } else if parts.len() == before {
                parts.push(ui::text("git.clean").to_owned());
            }
        } else if reading.unread {
            parts.push(ui::text("git.unread").to_owned());
        }
        Some(parts.join(" · "))
    }
}

pub fn mark_key(marked: Marked) -> &'static str {
    match (marked.mark, marked.inside) {
        (Mark::Conflicted, false) => "git.mark.conflicted",
        (Mark::Changed, false) => "git.mark.changed",
        (Mark::Staged, false) => "git.mark.staged",
        (Mark::New, false) => "git.mark.new",
        (Mark::Ignored, _) => "git.mark.ignored",
        (Mark::Conflicted, true) => "git.mark.inside.conflicted",
        (Mark::Changed, true) => "git.mark.inside.changed",
        (Mark::Staged, true) => "git.mark.inside.staged",
        (Mark::New, true) => "git.mark.inside.new",
    }
}
