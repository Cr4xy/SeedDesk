use super::*;
use crate::{
    read_bounded_owned_file, validate_chat_identity, ScriptedTurnRecord, SCRIPTED_TURN_SCHEMA,
    SHARED_CHAT_ARCHIVED_SUFFIX,
};
use anyhow::{anyhow, bail, ensure, Context, Result};
use seeddesk_core::lock_diagnostics::CrossProcessLockPurpose;
use seeddesk_workflow::mutator_archive::{
    archive_request_path, archive_request_present, chat_keeps_worktree, keep_worktree_path,
    pending_archive_request, settle_archive_requests, taken_archive_request_path, ArchiveRequest,
    MUTATOR_CHAT_DELETING_SUFFIX,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    io,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

/// One raw ultimate donor, selected as a whole rather than separate minima.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SchedulerDonor {
    pub category: u8,
    pub row: Option<u32>,
    pub origin: [u8; 32],
    pub arrived_unix_ms: Option<u64>,
}

impl SchedulerDonor {
    pub fn key(&self) -> (u8, bool, u32, bool, u64, [u8; 32]) {
        (
            self.category,
            self.row.is_none(),
            self.row.unwrap_or(0),
            self.row.is_none() && self.arrived_unix_ms.is_none(),
            if self.row.is_none() {
                self.arrived_unix_ms.unwrap_or(0)
            } else {
                0
            },
            self.origin,
        )
    }
}

/// The receiver's unmodified choices, its independently identified donor,
/// and the full priority tuple published for `SDScheduler`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SchedulerChatStanding {
    pub category: u8,
    pub row: Option<u32>,
    pub side_queue: bool,
    pub effective: Option<SchedulerDonor>,
    pub priority: Vec<i64>,
}

impl SchedulerChatStanding {
    /// 0 = Priority, 1 = Merge Manager repair, 2 = Normal.
    pub fn effective_category(&self) -> u8 {
        self.effective.map_or(self.category, |donor| donor.category)
    }

    pub fn effective_queue(&self) -> &'static str {
        if self.side_queue && matches!(self.effective_category(), 0 | 2) {
            seeddesk_workflow::sdscheduler_ipc::SIDE_QUEUE
        } else {
            seeddesk_workflow::sdscheduler_ipc::MAIN_QUEUE
        }
    }
}

/// Per-chat subdirs under shared_state_directory holding standing.json, bind-mounted read-only into
/// only that chat's gate sandbox so multi-submit gates see live queue/priority updates without
/// exposing other chats.
pub const CHAT_STANDINGS_DIRECTORY_NAME: &str = "mutator-chat-standings";
pub const SANDBOX_CHAT_STANDING_MOUNT: &str = "/run/seeddesk-chat-standing";
pub const SANDBOX_CHAT_STANDING_FILE: &str = "standing.json";

/// The longest user-chosen chat name that is stored. The sidebar shows a
/// truncated prefix anyway; the cap only keeps the stored file honest.
pub const CHAT_NAME_MAX_CHARACTERS: usize = 120;
/// The sidecar file a chat's user-chosen display name is stored in, beside
/// its log. Unlike the log it has no fixed owner: any window may atomically
/// replace it, so even a chat whose window is gone can still be renamed.
pub const CHAT_NAME_SUFFIX: &str = ".name";
/// More than a name file can honestly hold. A longer file is read only this
/// far, and the sanitized first slice of it is what the cap in
/// [`CHAT_NAME_MAX_CHARACTERS`] then bounds.
pub const MAX_CHAT_NAME_FILE_BYTES: u64 = 4096;
/// Presence-only archive sidecar with no fixed owner (last write wins), mutated only under the
/// chat's workspace lifecycle claim. When removal holds that claim, requests queue in
/// seeddesk_workflow::mutator_archive, which readers honor first and the claim holder applies
/// before releasing.
pub const CHAT_ARCHIVED_SUFFIX: &str = SHARED_CHAT_ARCHIVED_SUFFIX;
/// Durable deletion-intent marker for never-used chats, kept while the isolated host and worktree
/// quiesce. Unlike archive, it hides the chat from both sidebar lists until cleanup removes all
/// resources and the marker.
pub const CHAT_DELETING_SUFFIX: &str = MUTATOR_CHAT_DELETING_SUFFIX;
pub const EMPTY_CHAT_DELETION_PENDING: &[u8] = b"pending\n";
pub const EMPTY_CHAT_DELETION_COMMITTED: &[u8] = b"committed\n";
/// Sidecar excusing a chat from the title-bar attention sign only (listing/merging/reading
/// unaffected), with no fixed owner (last write wins). Empty excuses until re-counted; a Unix-epoch
/// seconds line excuses until that time (ChatExcuse).
pub const CHAT_EXCUSED_SUFFIX: &str = ".excused";
/// The most a well-formed excuse marker holds: an epoch second and its
/// newline.
const MAX_CHAT_EXCUSE_FILE_BYTES: u64 = 32;
/// Presence-only auto-merge sidecar with no fixed owner (last write wins), merging on agent finish
/// and exact-commit gate pass (Try offers queue as Merge untested without preview). The chat host
/// still authorizes the exact commit and re-checks the marker.
pub const CHAT_AUTO_MERGE_SUFFIX: &str = ".auto-merge";
/// Presence-only sidebar fold marker for a coordinator subtree with no fixed owner (last write
/// wins). Purely visual: folded chats still run, wait, and count toward the attention sign.
pub const CHAT_SUBTREE_COLLAPSED_SUFFIX: &str = ".subtree-collapsed";
/// Fixed-offset record updated in place via pwrite so concurrent field writes do not clobber one
/// another.
pub const CHAT_PRIORITY_SUFFIX: &str = ".priority";
/// The whole content of a marked chat's sidecar. Anything else, an empty file
/// included, is an unmarked chat.
pub const CHAT_HIGH_PRIORITY_MARK: u8 = b'1';
pub const CHAT_NORMAL_PRIORITY_MARK: u8 = b'0';
/// How many bytes follow the mark: the chat's position in the working list as
/// that many zero-padded decimal digits. Anything else there, a short file included, is a
/// chat without a place, which the pool serves after every placed chat.
pub const CHAT_QUEUE_PLACE_DIGITS: usize = 10;
const CHAT_QUEUE_UNPLACED: [u8; CHAT_QUEUE_PLACE_DIGITS] = *b"----------";
/// The byte after the place of a chat that carries the Merge Manager's
/// current repair.
/// Anything else there, a short file included, is a chat doing its own work.
pub const CHAT_MERGE_REPAIR_MARK: u8 = b'M';
const CHAT_OWN_WORK_MARK: u8 = b'-';
const CHAT_MERGE_REPAIR_OFFSET: u64 = 1 + CHAT_QUEUE_PLACE_DIGITS as u64;
/// The byte after the repair byte of a chat its reader moved to the side
/// queue. Anything
/// else there, a short file included, is a chat in the main queue.
pub const CHAT_SIDE_QUEUE_MARK: u8 = b'S';
const CHAT_MAIN_QUEUE_MARK: u8 = b'-';
const CHAT_QUEUE_OFFSET: u64 = CHAT_MERGE_REPAIR_OFFSET + 1;
/// The byte after the queue of a chat a Priority chat is parked waiting for,
/// directly or through other chats. Its gates queue in the Priority class without
/// the chat being marked, which only its reader's press does.
pub const CHAT_LENT_HIGH_PRIORITY_MARK: u8 = b'H';
/// The same byte of a chat the chat carrying the Merge Manager's current
/// repair is parked waiting for: its gates queue in the manager's class. Anything
/// else there, a short file included, lends nothing.
pub const CHAT_LENT_MERGE_MANAGER_MARK: u8 = b'M';
const CHAT_LENT_NOTHING_MARK: u8 = b'-';
const CHAT_LENT_CLASS_OFFSET: u64 = CHAT_QUEUE_OFFSET + 1;
/// Lent placement layout after the lending byte: L, class (H/M/C), 10 place digits/dashes, queue
/// (S/-), and 10 member-order digits/dashes. Rewritten in one write without touching the person's
/// mark or queue.
const CHAT_LENT_PLACEMENT_OFFSET: u64 = CHAT_LENT_CLASS_OFFSET + 1;
const CHAT_LENT_PLACEMENT_BYTES: usize = 3 + 2 * CHAT_QUEUE_PLACE_DIGITS;

fn open_chat_priority_mark(path: &Path, create: bool) -> io::Result<fs::File> {
    open_chat_priority_file(path, create, create)
}

fn open_chat_priority_file(path: &Path, write: bool, create: bool) -> io::Result<fs::File> {
    let file = OpenOptions::new()
        .read(true)
        .write(write)
        .create(create)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.uid() != unsafe { libc::geteuid() } {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the chat priority mark is not a regular file owned by this user",
        ));
    }
    Ok(file)
}
/// Sidecar storing a chat's sidebar drag order, with no fixed owner (any window may update it).
/// Chats without one sort after all placed chats in creation order.
pub const CHAT_ORDER_SUFFIX: &str = ".order";
/// More than an order sidecar can honestly hold: its whole content is one
/// decimal list position. A larger or malformed file reads as no recorded
/// position, never as an error.
pub const MAX_CHAT_ORDER_FILE_BYTES: u64 = 64;
/// One-way marker written once after initial checkout and before any provider sees the opening
/// message. Distinguishes pre-materialization absence from later damage: an archived checkout may
/// recreate from its branch, but a branch lost afterward must never be silently recreated from
/// base.
pub const CHAT_WORKSPACE_MATERIALIZED_SUFFIX: &str = ".workspace-materialized";
const CHAT_WORKSPACE_MATERIALIZED_MARKER: &[u8] = b"materialized\n";
/// Sidecar holding a 32-hex group ID with no fixed owner (changes notify all windows). Fan-outs use
/// the origin chat's ID; menu-created groups use a fresh ID so they never collide into a
/// member-named group.
pub const CHAT_GROUP_SUFFIX: &str = ".group";
/// More than a group marker can honestly hold: its whole content is one
/// 32-hex chat identity. A larger or malformed file reads as no group, never
/// as an error, so a bad sidecar costs a chat its bracket and never the chat.
pub const MAX_CHAT_GROUP_FILE_BYTES: u64 = 256;
/// Write-once sidecar recording the parent chat ID (never rewritten or cleared). Deliberately
/// distinct from .group: chats remain independent for moving/archiving and only render a
/// left-margin link.
pub const CHAT_SPAWNED_BY_SUFFIX: &str = ".spawned-by";
/// More than a descent marker can honestly hold: its whole content is one
/// 32-hex chat identity. A larger or malformed file reads as no parent, never
/// as an error, so a bad sidecar costs a chat its thread and never the chat.
pub const MAX_CHAT_SPAWNED_BY_FILE_BYTES: u64 = 256;

const MAX_CHAT_COMMAND_LINE_ORIGIN_FILE_BYTES: u64 = 256;

const COMMAND_LINE_ORIGIN_MARKER: &str = "command-line";

/// Write-once sidecar marking a CLI-prepared chat (contents: COMMAND_LINE_ORIGIN_MARKER), never
/// rewritten or cleared; malformed files read as absent rather than erroring.
const CHAT_COMMAND_LINE_ORIGIN_SUFFIX: &str = ".prepared-from-command-line";
/// One-shot sidecar (COMMAND_LINE_START_MARKER) written before discovery and spent by the taking
/// window: starts immediately only if terminal_chats_start_mutator_chats is set, otherwise the chat
/// stays waiting like any prepared chat.
const CHAT_COMMAND_LINE_START_SUFFIX: &str = ".start-from-command-line";
const COMMAND_LINE_START_MARKER: &str = "start";
/// Spent sidecar marking a scripted first turn, removed once the program finishes. Unlike other
/// sidecars, an unreadable/incompatible file fails closed as a refusal rather than absent so a
/// model is never started on a program prompt.
const CHAT_SCRIPTED_TURN_SUFFIX: &str = ".scripted-turn";
/// More than a scripted-turn record can honestly hold: a schema number, one
/// program name and one commit.
const MAX_CHAT_SCRIPTED_TURN_FILE_BYTES: u64 = 4 * 1024;
/// The sidecar a chat host leaves when it could not start for a reason that
/// waiting will not mend, beside the chat's log. See
/// [`ChatStartupRefusal`].
const CHAT_STARTUP_REFUSAL_SUFFIX: &str = ".startup-refused";
/// More than a startup refusal can honestly hold: a schema number, one reason
/// word, one timestamp, and an optional detail sentence naming the refused
/// folder.
const MAX_CHAT_STARTUP_REFUSAL_FILE_BYTES: u64 = 32 * 1024;
const CHAT_STARTUP_REFUSAL_SCHEMA: u32 = 1;

/// Permanent/structured host-start refusal reasons (window otherwise only sees child process exit).
/// Record and checkout refusals stop automatic retries; Capacity keeps retrying while explaining
/// why saved input waits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatStartupRefusalReason {
    /// A transient admission refusal; the saved submission keeps retrying.
    Capacity,
    /// The chat's saved record is missing its opening entry or names another
    /// chat.
    RecordDamaged,
    /// The checkout the chat recorded is outside this repository's worktree
    /// storage, or is on a branch outside the chat's own `mutator/<identity>/`
    /// namespace. The chat's own side branches and a detached HEAD start.
    WorkspaceMoved,
    /// The chat's checkout is gone and so is the branch it would be restored
    /// from.
    BranchGone,
    /// Another account can rename or replace folders in the storage base the
    /// chat's checkout is kept below.
    StorageNotPrivate,
    /// The chat was prepared with a checkout of its own, as SeedDesk did
    /// before chats had workspaces, and never started. Such a checkout is no
    /// longer made; the prepared opening stays in the chat store.
    OldCheckoutNeverStarted,
    /// A folder listed under Settings → General → Read-only directories cannot
    /// be opened for chats (for example it is missing, leads through a link,
    /// overlaps worktree storage, or is a place chats must not see).
    ReadOnlyDirectory,
    /// Neither of the host certificate bundle paths a Quarantine review cell
    /// looks for leads to a non-empty regular file.
    CertificatesMissing,
}

impl ChatStartupRefusalReason {
    pub fn of(error: &anyhow::Error) -> Option<(Self, Option<String>)> {
        let reason = error.downcast_ref::<Self>().copied()?;
        let detail = if reason == Self::ReadOnlyDirectory {
            error.chain().rev().nth(1).map(ToString::to_string)
        } else {
            None
        };
        Some((reason, detail))
    }

    pub fn explanation(self) -> &'static str {
        match self {
            Self::Capacity => "Waiting for chat capacity · your message is saved",
            Self::RecordDamaged => {
                "This chat could not start because its saved record is damaged. Nothing will retry on its own: open the chat again from the list, or restart the Mutator, to try once more, or archive it and continue the work in a new chat."
            }
            Self::WorkspaceMoved => {
                "This chat could not start because its checkout is no longer where it was recorded, or is on a branch that belongs to something other than this chat. Nothing will retry on its own: put the checkout back on the chat's branch and open the chat again from the list, or archive it and continue the work in a new chat."
            }
            Self::BranchGone => {
                "This chat could not start because its checkout and the Git branch it would be restored from are both gone. Nothing will retry on its own: archive it and continue the work in a new chat."
            }
            Self::StorageNotPrivate => {
                "This chat could not start because another account on this computer can rename or replace folders in its worktree storage location. Nothing will retry on its own: Settings → Worktree storage names the location and the command that fixes it; run it, then open the chat again from the list."
            }
            Self::OldCheckoutNeverStarted => {
                "This chat could not start because it was prepared by an older SeedDesk, for a kind of checkout SeedDesk no longer makes. Nothing will retry on its own: its prepared opening is still saved with this chat, so start a new chat with the same text."
            }
            Self::ReadOnlyDirectory => {
                "This chat could not start because a folder under Read-only directories cannot be shown to chats. Nothing will retry on its own: remove that folder in Settings → General → Read-only directories, or bring it back if it is missing, then open the chat again from the list."
            }
            Self::CertificatesMissing => {
                "This review could not start because this computer's list of trusted certificates is missing: there is neither /etc/ssl/certs/ca-certificates.crt nor /etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem. Nothing will retry on its own: install the system package ca-certificates, or reinstall it if it is already there, then open the chat again from the list."
            }
        }
    }
}

/// A reason is carried as the root cause of the startup error it explains,
/// so the error keeps its own sentence and the host can still find it.
impl std::error::Error for ChatStartupRefusalReason {}

impl std::fmt::Display for ChatStartupRefusalReason {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Capacity => "Waiting for chat capacity",
            Self::RecordDamaged => "the chat's saved record is damaged",
            Self::WorkspaceMoved => "the chat's checkout moved",
            Self::BranchGone => "the chat's checkout and branch are gone",
            Self::StorageNotPrivate => {
                "the chat's worktree storage can be changed by another account"
            }
            Self::OldCheckoutNeverStarted => {
                "the chat was prepared for a checkout SeedDesk no longer makes"
            }
            Self::ReadOnlyDirectory => {
                "a folder under Read-only directories cannot be shown to chats"
            }
            Self::CertificatesMissing => "this computer's certificate bundle is missing",
        })
    }
}

/// Startup refusal written by the host before exiting and cleared on later success. The window only
/// accepts a refusal written after its start request so stale files cannot misattribute a different
/// failure.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatStartupRefusal {
    pub schema: u32,
    pub reason: ChatStartupRefusalReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub at_unix_ms: u64,
}

const CHAT_APPLICATION_CRASH_ORIGIN_SUFFIX: &str = ".prepared-from-application-crash";
/// The same marker for an appearance the desktop's automatic recovery
/// abandoned: its one line is the incident the theme and desktop build are
/// known by.
const CHAT_APPEARANCE_CRASH_ORIGIN_SUFFIX: &str = ".prepared-from-appearance-crash";
/// The same marker for an Asset Repository's apps the builder could not
/// build: its one line is the incident the failed build is known by.
const CHAT_APP_BUILD_FAILURE_ORIGIN_SUFFIX: &str = ".prepared-from-app-build-failure";
const MAX_CHAT_APPLICATION_CRASH_ORIGIN_FILE_BYTES: u64 = 256;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EmptyChatDeletionState {
    Pending,
    Committed,
}

/// How long a reader took a chat out of the title bar's attention sign.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatExcuse {
    /// Until the same row counts it again.
    Forever,
    /// Until this wall-clock moment, in whole seconds since the Unix epoch,
    /// from which on the chat counts again by itself.
    Until(u64),
}

impl ChatExcuse {
    /// The excuse that lasts `length` from `now`, a [`seeddesk_core::clock::wall`]
    /// reading as time since the epoch, or until it is taken back when
    /// `length` is `None`.
    pub fn lasting(length: Option<Duration>, now: Duration) -> Self {
        match length {
            None => Self::Forever,
            Some(length) => Self::Until(now.saturating_add(length).as_secs()),
        }
    }

    /// Whether the excuse still stands at `now`, a [`seeddesk_core::clock::wall`]
    /// reading as time since the epoch.
    pub fn stands_at(self, now: Duration) -> bool {
        match self {
            Self::Forever => true,
            Self::Until(until) => now.as_secs() < until,
        }
    }

    /// What the marker holds for this excuse. An excuse until counted again
    /// is the empty marker every Mutator before timed excuses wrote.
    fn contents(self) -> Vec<u8> {
        match self {
            Self::Forever => Vec::new(),
            Self::Until(until) => format!("{until}\n").into_bytes(),
        }
    }

    fn parse(contents: &[u8]) -> Option<Self> {
        if contents.is_empty() {
            return Some(Self::Forever);
        }
        let digits = contents.strip_suffix(b"\n")?;
        if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
            return None;
        }
        std::str::from_utf8(digits)
            .ok()?
            .parse()
            .ok()
            .map(Self::Until)
    }
}
impl ChatStore {
    /// Read the display name sidecar, or None if missing/unreadable/empty after sanitization. A bad
    /// sidecar must never fail the chat; the title falls back to the first message.
    pub fn read_chat_name(&self, identity: &str) -> Option<String> {
        let bytes = read_owned_sidecar_bytes(&self.name_path(identity), MAX_CHAT_NAME_FILE_BYTES)?;
        let name = sanitize_chat_name(&String::from_utf8_lossy(&bytes));
        (!name.is_empty()).then_some(name)
    }

    /// Atomically set or clear the chat's display name sidecar so concurrent window writes race
    /// cleanly (last rename wins) and readers never see torn writes.
    pub fn write_chat_name(&self, identity: &str, name: &str) -> Result<()> {
        let path = self.name_path(identity);
        if name.is_empty() {
            self.remove_sidecar(&path, "chat name")?;
            self.publish_chat_change(identity);
            return Ok(());
        }
        let _lifecycle =
            self.claim_retained_chat_write(identity, CrossProcessLockPurpose::WorkspaceChatName)?;
        self.replace_sidecar(&path, name.as_bytes())?;
        self.publish_chat_change(identity);
        Ok(())
    }

    pub fn archived_path(&self, identity: &str) -> PathBuf {
        self.directory
            .join(format!("{identity}{CHAT_ARCHIVED_SUFFIX}"))
    }

    /// Where an archive change waits while a removal holds the chat's
    /// workspace lifecycle claim.
    pub fn archive_request_path(&self, identity: &str) -> PathBuf {
        archive_request_path(&self.directory, identity)
    }

    /// Where a settlement keeps the archive change it is applying.
    pub fn taken_archive_request_path(&self, identity: &str) -> PathBuf {
        taken_archive_request_path(&self.directory, identity)
    }

    pub fn deleting_path(&self, identity: &str) -> PathBuf {
        self.directory
            .join(format!("{identity}{CHAT_DELETING_SUFFIX}"))
    }

    pub fn excused_path(&self, identity: &str) -> PathBuf {
        self.directory
            .join(format!("{identity}{CHAT_EXCUSED_SUFFIX}"))
    }

    pub fn auto_merge_path(&self, identity: &str) -> PathBuf {
        self.directory
            .join(format!("{identity}{CHAT_AUTO_MERGE_SUFFIX}"))
    }

    /// The marker beside a chat whose person keeps its worktree when it is
    /// archived (`MUTATOR_CHAT_KEEP_WORKTREE_SUFFIX`, which the merge
    /// manager's reaper reads as well).
    pub fn keep_worktree_path(&self, identity: &str) -> PathBuf {
        keep_worktree_path(&self.directory, identity)
    }

    pub fn subtree_collapsed_path(&self, identity: &str) -> PathBuf {
        self.directory
            .join(format!("{identity}{CHAT_SUBTREE_COLLAPSED_SUFFIX}"))
    }

    pub fn priority_path(&self, identity: &str) -> PathBuf {
        self.directory
            .join(format!("{identity}{CHAT_PRIORITY_SUFFIX}"))
    }

    /// Where earlier Mutators published a whole standing record beside the
    /// chat's log. Nothing writes or reads it any more; deleting a chat still
    /// removes one an earlier Mutator left behind.
    pub fn scheduler_standing_path(&self, identity: &str) -> PathBuf {
        self.directory
            .join(format!("{identity}.scheduler-standing.json"))
    }

    pub fn sandbox_standing_dir(&self, identity: &str) -> PathBuf {
        self.shared_state_directory
            .join(CHAT_STANDINGS_DIRECTORY_NAME)
            .join(identity)
    }

    pub fn sandbox_standing_path(&self, identity: &str) -> PathBuf {
        self.sandbox_standing_dir(identity)
            .join(SANDBOX_CHAT_STANDING_FILE)
    }

    fn ensure_sandbox_standing_dir(&self, identity: &str) -> Result<PathBuf> {
        validate_chat_identity(identity)?;
        let root = crate::create_or_verify_real_subdirectory(
            &self.shared_state_directory,
            Path::new(CHAT_STANDINGS_DIRECTORY_NAME),
            "Mutator chat standings directory",
        )?;
        crate::create_or_verify_real_subdirectory(
            &root,
            Path::new(identity),
            "chat sandbox standing directory",
        )
    }

    fn publish_sandbox_standing(
        &self,
        identity: &str,
        queue: &str,
        priority: &[i64],
    ) -> Result<()> {
        let dir = self.ensure_sandbox_standing_dir(identity)?;
        let mut standing = serde_json::json!({
            "schema_version": 1,
            "queue": queue,
            "priority": priority,
        });
        // Older unmerged chat branches read queue from LEGACY_QUEUE_FIELD and ignore the file if
        // missing.
        standing[seeddesk_workflow::sdscheduler_ipc::LEGACY_QUEUE_FIELD] = queue.into();
        let encoded = serde_json::to_vec(&standing).context("encode chat sandbox standing")?;
        crate::templates::publish_owned_file(
            &dir,
            &dir.join(SANDBOX_CHAT_STANDING_FILE),
            ".standing",
            &encoded,
            "chat sandbox standing",
        )
    }

    /// Ensure the chat's standing dir and standing.json exist before sandbox bind-mount. Preserves
    /// any richer Mutator-published standing (e.g. coordinator tree path or wait-graph loan),
    /// seeding from .priority only if absent/invalid.
    pub fn ensure_sandbox_standing_seeded(&self, identity: &str) -> Result<PathBuf> {
        let dir = self.ensure_sandbox_standing_dir(identity)?;
        let file = dir.join(SANDBOX_CHAT_STANDING_FILE);
        if fs::symlink_metadata(&file)
            .is_ok_and(|meta| meta.is_file() && !meta.file_type().is_symlink())
        {
            return Ok(dir);
        }
        let high = self.read_chat_high_priority(identity);
        let repair = self.read_chat_carries_merge_repair_byte(identity);
        let side = self.read_chat_side_queue(identity);
        let place = self.read_chat_queue_place(identity);
        let (tier, queue) = if high {
            (
                seeddesk_workflow::sdscheduler_ipc::TIER_HIGH_PRIORITY,
                if side {
                    seeddesk_workflow::sdscheduler_ipc::SIDE_QUEUE
                } else {
                    seeddesk_workflow::sdscheduler_ipc::MAIN_QUEUE
                },
            )
        } else if repair {
            (
                seeddesk_workflow::sdscheduler_ipc::TIER_MERGE_MANAGER,
                seeddesk_workflow::sdscheduler_ipc::MAIN_QUEUE,
            )
        } else {
            (
                seeddesk_workflow::sdscheduler_ipc::TIER_NORMAL,
                if side {
                    seeddesk_workflow::sdscheduler_ipc::SIDE_QUEUE
                } else {
                    seeddesk_workflow::sdscheduler_ipc::MAIN_QUEUE
                },
            )
        };
        let priority = vec![
            seeddesk_workflow::sdscheduler_ipc::APP_TIER_MUTATOR,
            tier,
            seeddesk_workflow::sdscheduler_ipc::row_rank(place),
        ];
        self.publish_sandbox_standing(identity, queue, &priority)?;
        Ok(dir)
    }

    pub fn remove_sandbox_standing_dir(&self, identity: &str) -> Result<()> {
        validate_chat_identity(identity)?;
        let root = self
            .shared_state_directory
            .join(CHAT_STANDINGS_DIRECTORY_NAME);
        let root_meta = match fs::symlink_metadata(&root) {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error).context("inspect Mutator chat standings directory"),
        };
        ensure!(
            root_meta.is_dir()
                && !root_meta.file_type().is_symlink()
                && root_meta.uid() == unsafe { libc::geteuid() },
            "Mutator chat standings directory is not an owned real directory"
        );
        let dir = root.join(identity);
        let dir_meta = match fs::symlink_metadata(&dir) {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error).context("inspect deleted chat standing directory"),
        };
        ensure!(
            dir_meta.is_dir()
                && !dir_meta.file_type().is_symlink()
                && dir_meta.uid() == unsafe { libc::geteuid() },
            "deleted chat standing directory is not an owned real directory"
        );
        for entry in fs::read_dir(&dir).context("read deleted chat standing directory")? {
            let entry = entry.context("iterate deleted chat standing directory")?;
            let path = entry.path();
            if fs::symlink_metadata(&path).is_ok_and(|meta| !meta.is_dir()) {
                match fs::remove_file(&path) {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => {
                        return Err(error).with_context(|| {
                            format!("remove deleted chat standing file {}", path.display())
                        });
                    }
                }
            }
        }
        match fs::remove_dir(&dir) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("remove deleted chat standing directory"),
        }
        crate::sync_directory(&root, "Mutator chat standings directory")
    }

    /// Publish queue and priority tuple to the chat's sandbox-mounted standing.json. Intentionally
    /// writes nothing beside the chat's log, as nothing reads a standing record there.
    pub fn publish_chat_scheduler_standing(
        &self,
        identity: &str,
        standing: &SchedulerChatStanding,
    ) -> Result<()> {
        self.publish_sandbox_standing(identity, standing.effective_queue(), &standing.priority)
    }

    /// Whether the reader marked this chat a Priority chat. An absent,
    /// unreadable or foreign sidecar means unmarked, because a bad file must
    /// never put a chat ahead of everybody else's work.
    pub fn read_chat_high_priority(&self, identity: &str) -> bool {
        use std::os::unix::fs::FileExt;
        let Ok(file) = open_chat_priority_mark(&self.priority_path(identity), false) else {
            return false;
        };
        let mut mark = [0_u8; 1];
        matches!(file.read_at(&mut mark, 0), Ok(1)) && mark[0] == CHAT_HIGH_PRIORITY_MARK
    }

    /// Mark the chat a Priority chat, or return it to the ordinary order. One
    /// byte is rewritten in the file that is already there, so the requests a
    /// running gate has standing in a queue read the new mark within a second.
    pub fn write_chat_high_priority(&self, identity: &str, marked: bool) -> Result<()> {
        use std::os::unix::fs::FileExt;
        validate_chat_identity(identity)?;
        let mark = if marked {
            CHAT_HIGH_PRIORITY_MARK
        } else {
            CHAT_NORMAL_PRIORITY_MARK
        };
        open_chat_priority_mark(&self.priority_path(identity), true)
            .and_then(|file| file.write_all_at(&[mark], 0))
            .with_context(|| format!("store the priority mark of chat {identity}"))?;
        self.publish_chat_change(identity);
        Ok(())
    }

    /// Whether the reader moved this chat to the side queue. An absent,
    /// unreadable or foreign sidecar means the main queue, where every chat
    /// nobody moved flows.
    pub fn read_chat_side_queue(&self, identity: &str) -> bool {
        use std::os::unix::fs::FileExt;
        let Ok(file) = open_chat_priority_mark(&self.priority_path(identity), false) else {
            return false;
        };
        let mut mark = [0_u8; 1];
        matches!(file.read_at(&mut mark, CHAT_QUEUE_OFFSET), Ok(1))
            && mark[0] == CHAT_SIDE_QUEUE_MARK
    }

    /// In-place single-byte rewrite toggling main vs side queue in the existing file so concurrent
    /// Priority, place, or repair writes at other offsets are never clobbered and running gates see
    /// the change within a second.
    pub fn write_chat_side_queue(&self, identity: &str, side: bool) -> Result<()> {
        use std::os::unix::fs::FileExt;
        validate_chat_identity(identity)?;
        let mark = if side {
            CHAT_SIDE_QUEUE_MARK
        } else {
            CHAT_MAIN_QUEUE_MARK
        };
        open_chat_priority_mark(&self.priority_path(identity), true)
            .and_then(|file| file.write_all_at(&[mark], CHAT_QUEUE_OFFSET))
            .with_context(|| format!("store the queue of chat {identity}"))?;
        self.publish_chat_change(identity);
        Ok(())
    }

    /// Rewrites only the queue-place bytes so racing Priority marks are kept; emits no change
    /// notice.
    /// Never creates a file for `None` so a chat being deleted cannot get one back.
    pub fn write_chat_queue_place(&self, identity: &str, place: Option<u32>) -> Result<()> {
        use std::os::unix::fs::FileExt;
        validate_chat_identity(identity)?;
        let path = self.priority_path(identity);
        let file = match open_chat_priority_file(&path, true, place.is_some()) {
            Ok(file) => file,
            Err(error) if place.is_none() && error.kind() == io::ErrorKind::NotFound => {
                return Ok(());
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("store the queue place of chat {identity}"));
            }
        };
        let wanted = match place {
            Some(place) => {
                let digits = format!("{place:0width$}", width = CHAT_QUEUE_PLACE_DIGITS);
                let mut wanted = CHAT_QUEUE_UNPLACED;
                wanted.copy_from_slice(digits.as_bytes());
                wanted
            }
            None => CHAT_QUEUE_UNPLACED,
        };
        let mut stored = [0_u8; CHAT_QUEUE_PLACE_DIGITS];
        if matches!(file.read_at(&mut stored, 1), Ok(read) if read == stored.len())
            && stored == wanted
        {
            return Ok(());
        }
        file.write_all_at(&wanted, 1)
            .with_context(|| format!("store the queue place of chat {identity}"))
    }

    /// Rewrites only the merge-repair byte so racing Priority marks or places are not undone.
    /// Never creates a file when `false` so a chat being deleted cannot get one back.
    pub fn write_chat_carries_merge_repair(&self, identity: &str, carries: bool) -> Result<()> {
        use std::os::unix::fs::FileExt;
        validate_chat_identity(identity)?;
        let path = self.priority_path(identity);
        let file = match open_chat_priority_file(&path, true, carries) {
            Ok(file) => file,
            Err(error) if !carries && error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("store whether chat {identity} carries the Merge Manager's repair")
                });
            }
        };
        let mut stored = [0_u8; 1];
        let stored_carries = matches!(file.read_at(&mut stored, CHAT_MERGE_REPAIR_OFFSET), Ok(1))
            && stored[0] == CHAT_MERGE_REPAIR_MARK;
        if stored_carries == carries {
            return Ok(());
        }
        let mark = if carries {
            CHAT_MERGE_REPAIR_MARK
        } else {
            CHAT_OWN_WORK_MARK
        };
        file.write_all_at(&[mark], CHAT_MERGE_REPAIR_OFFSET)
            .with_context(|| {
                format!("store whether chat {identity} carries the Merge Manager's repair")
            })
    }

    fn read_chat_carries_merge_repair_byte(&self, identity: &str) -> bool {
        use std::os::unix::fs::FileExt;
        let Ok(file) = open_chat_priority_mark(&self.priority_path(identity), false) else {
            return false;
        };
        let mut stored = [0_u8; 1];
        matches!(file.read_at(&mut stored, CHAT_MERGE_REPAIR_OFFSET), Ok(1))
            && stored[0] == CHAT_MERGE_REPAIR_MARK
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn read_chat_carries_merge_repair(&self, identity: &str) -> bool {
        self.read_chat_carries_merge_repair_byte(identity)
    }

    /// Rewrites only the lent-class byte so racing Priority marks or places are preserved.
    /// Never creates a file when `None` so a chat being deleted cannot get one back.
    pub fn write_chat_lent_class(
        &self,
        identity: &str,
        lent: Option<crate::wait_graph::QueueClass>,
    ) -> Result<()> {
        use crate::wait_graph::QueueClass;
        use std::os::unix::fs::FileExt;
        validate_chat_identity(identity)?;
        let wanted = match lent {
            Some(QueueClass::HighPriority) => CHAT_LENT_HIGH_PRIORITY_MARK,
            Some(QueueClass::MergeManager) => CHAT_LENT_MERGE_MANAGER_MARK,
            Some(QueueClass::Chat) | None => CHAT_LENT_NOTHING_MARK,
        };
        let lends = wanted != CHAT_LENT_NOTHING_MARK;
        let path = self.priority_path(identity);
        let file = match open_chat_priority_file(&path, true, lends) {
            Ok(file) => file,
            Err(error) if !lends && error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("store the class chat {identity} is lent"));
            }
        };
        let mut stored = [0_u8; 1];
        let read = file.read_at(&mut stored, CHAT_LENT_CLASS_OFFSET);
        if (matches!(read, Ok(1)) && stored[0] == wanted) || (matches!(read, Ok(0)) && !lends) {
            return Ok(());
        }
        file.write_all_at(&[wanted], CHAT_LENT_CLASS_OFFSET)
            .with_context(|| format!("store the class chat {identity} is lent"))
    }

    /// Publishes or clears a lent placement while keeping legacy place/class bytes compatible.
    /// Extension readers take its class and queue verbatim even if a member's own choices outrank
    /// its root.
    pub fn write_chat_lent_placement(
        &self,
        identity: &str,
        placement: Option<crate::wait_graph::LentQueuePlacement>,
    ) -> Result<()> {
        use crate::wait_graph::QueueClass;
        use std::os::unix::fs::FileExt;
        validate_chat_identity(identity)?;
        let mut wanted = [b'-'; CHAT_LENT_PLACEMENT_BYTES];
        if let Some(placement) = placement {
            wanted[0] = b'L';
            wanted[1] = match placement.standing.class {
                QueueClass::HighPriority => b'H',
                QueueClass::MergeManager => b'M',
                QueueClass::Chat => b'C',
            };
            for (offset, place) in [
                (2, placement.standing.place),
                (3 + CHAT_QUEUE_PLACE_DIGITS, placement.list_place),
            ] {
                if let Some(place) = place {
                    let digits = format!("{place:0width$}", width = CHAT_QUEUE_PLACE_DIGITS);
                    wanted[offset..offset + CHAT_QUEUE_PLACE_DIGITS]
                        .copy_from_slice(digits.as_bytes());
                }
            }
            wanted[2 + CHAT_QUEUE_PLACE_DIGITS] = if placement.side_queue { b'S' } else { b'-' };
        }
        let file =
            match open_chat_priority_file(&self.priority_path(identity), true, placement.is_some())
            {
                Ok(file) => file,
                Err(error) if placement.is_none() && error.kind() == io::ErrorKind::NotFound => {
                    return Ok(())
                }
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("store the placement chat {identity} is lent"))
                }
            };
        let mut stored = [0_u8; CHAT_LENT_PLACEMENT_BYTES];
        let read = file.read_at(&mut stored, CHAT_LENT_PLACEMENT_OFFSET);
        if (matches!(read, Ok(read) if read == stored.len()) && stored == wanted)
            || (matches!(read, Ok(0)) && placement.is_none())
        {
            return Ok(());
        }
        file.write_all_at(&wanted, CHAT_LENT_PLACEMENT_OFFSET)
            .with_context(|| format!("store the placement chat {identity} is lent"))
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn read_chat_lent_class(&self, identity: &str) -> Option<u8> {
        use std::os::unix::fs::FileExt;
        let file = open_chat_priority_mark(&self.priority_path(identity), false).ok()?;
        let mut stored = [0_u8; 1];
        matches!(file.read_at(&mut stored, CHAT_LENT_CLASS_OFFSET), Ok(1))
            .then_some(stored[0])
            .filter(|mark| *mark != CHAT_LENT_NOTHING_MARK)
    }

    pub fn read_chat_queue_place(&self, identity: &str) -> Option<u32> {
        use std::os::unix::fs::FileExt;
        let file = open_chat_priority_mark(&self.priority_path(identity), false).ok()?;
        let mut stored = [0_u8; CHAT_QUEUE_PLACE_DIGITS];
        matches!(file.read_at(&mut stored, 1), Ok(read) if read == stored.len())
            .then(|| std::str::from_utf8(&stored).ok()?.parse().ok())
            .flatten()
    }

    fn read_owned_marker(&self, path: &Path) -> bool {
        open_owned_sidecar(path, "").ok().flatten().is_some()
    }

    /// Pending archive requests override the marker; unreadable/foreign sidecars read false so bad
    /// files never hide a chat.
    /// Checkout removal reads this under the lifecycle claim so a chat with a pending restore is
    /// not removed.
    pub fn read_chat_archived(&self, identity: &str) -> bool {
        match pending_archive_request(&self.directory, identity) {
            Some(request) => request.archived(),
            None => self.read_owned_marker(&self.archived_path(identity)),
        }
    }

    /// Unreadable, foreign, or malformed excuse sidecars read as `None` so bad files never silence
    /// a waiting chat.
    /// Expired excuses also read as `None` lazily on read, so no timer needs to remove the marker.
    pub fn read_chat_excuse(&self, identity: &str) -> Option<ChatExcuse> {
        let contents = read_bounded_owned_file(
            &self.excused_path(identity),
            MAX_CHAT_EXCUSE_FILE_BYTES,
            "chat attention excuse",
        )
        .ok()?;
        ChatExcuse::parse(&contents)
            .filter(|excuse| excuse.stands_at(seeddesk_core::clock::wall_since_epoch()))
    }

    /// Whether the reader put this chat into auto merge mode. An unreadable
    /// or foreign marker means it is not, because a bad sidecar must never
    /// merge work nobody asked to have merged.
    pub fn read_chat_auto_merge(&self, identity: &str) -> bool {
        self.read_owned_marker(&self.auto_merge_path(identity))
    }

    /// Unreadable or foreign keep-worktree markers read false for row/menu display.
    /// Actual removal calls `chat_keeps_worktree`, which refuses to decide on uninspectable
    /// markers.
    pub fn read_chat_keep_worktree(&self, identity: &str) -> bool {
        self.read_owned_marker(&self.keep_worktree_path(identity))
    }

    /// Whether archiving this chat keeps its worktree, as a removal decides
    /// it under the chat's workspace lifecycle claim.
    pub fn chat_keeps_worktree(&self, identity: &str) -> Result<bool> {
        chat_keeps_worktree(&self.directory, identity)
    }

    /// Whether the person folded away the chats under this one on the
    /// sidebar. An unreadable or foreign marker means they are shown,
    /// because a bad sidecar must never hide a chat.
    pub fn read_chat_subtree_collapsed(&self, identity: &str) -> bool {
        self.read_owned_marker(&self.subtree_collapsed_path(identity))
    }

    /// Whether this empty chat is being deleted rather than retained in the
    /// archive. The marker is deliberately as strict as the archive flag: an
    /// unreadable or foreign path cannot hide a conversation.
    pub fn read_chat_deleting(&self, identity: &str) -> bool {
        self.read_empty_chat_deletion_state(identity).is_some()
    }

    pub fn read_empty_chat_deletion_state(&self, identity: &str) -> Option<EmptyChatDeletionState> {
        let bytes = read_bounded_owned_file(
            &self.deleting_path(identity),
            EMPTY_CHAT_DELETION_COMMITTED.len() as u64,
            "empty-chat deletion marker",
        )
        .ok()?;
        match bytes.as_slice() {
            EMPTY_CHAT_DELETION_PENDING => Some(EmptyChatDeletionState::Pending),
            EMPTY_CHAT_DELETION_COMMITTED => Some(EmptyChatDeletionState::Committed),
            _ => None,
        }
    }

    /// Serializes retained-meaning writes against deletion: pending deletion yields while committed
    /// deletion refuses.
    /// Hold the returned claim through the atomic sidecar or frontend-checkpoint replacement.
    pub fn claim_retained_chat_write(
        &self,
        identity: &str,
        purpose: CrossProcessLockPurpose,
    ) -> Result<WorkspaceLifecycleClaim> {
        let lifecycle = self
            .claim_workspace_lifecycle(identity, purpose)?
            .ok_or_else(|| self.workspace_lifecycle_contention(identity, purpose))?;
        match self.read_empty_chat_deletion_state(identity) {
            Some(EmptyChatDeletionState::Pending) => {
                ensure!(
                    self.log_path(identity).exists(),
                    "cannot perform {} for deleted chat {identity}",
                    purpose.as_str()
                );
                self.remove_sidecar(
                    &self.deleting_path(identity),
                    "empty-chat deletion superseded by retained content",
                )?;
            }
            Some(EmptyChatDeletionState::Committed) => {
                bail!("chat {identity}'s deletion is already committed")
            }
            None => {}
        }
        Ok(lifecycle)
    }

    /// Flag the chat archived, or take the flag away.
    ///
    /// The marker changes under the chat's workspace lifecycle claim, which a
    /// workspace removal holds for as long as deleting a checkout takes. The
    /// press is never refused for that: when a removal holds the claim, the
    /// change is stored as an archive request, which every reader answers at
    /// once and the removal applies before it lets go — so a person pressing
    /// Restore while a cleanup finishes sees the chat restored, and the
    /// cleanup, which decides under the same claim, never removes a checkout
    /// whose restore was asked for. Creating the empty marker and removing it
    /// are each atomic on their own, so racing windows end with the later
    /// state and a reader never sees a torn flag.
    /// A chat whose provider database fold is unfinished stays archived until
    /// the archive reapers have finished or undone it; the error names the
    /// folder holding its safety copy.
    fn refuse_restore_during_journal_fold(&self, identity: &str) -> Result<()> {
        let common = self
            .shared_state_directory
            .parent()
            .context("shared state has no common Git directory")?;
        seeddesk_workflow::worktree_storage::catalogs::refuse_unfinished_journal_fold(
            common, identity,
        )
    }

    pub fn write_chat_archived(&self, identity: &str, archived: bool) -> Result<()> {
        let request = ArchiveRequest::of(archived);
        if archived {
            // An archived chat never keeps going, and restoring it does not
            // bring Keep Going back: the person switches it on again.
            self.switch_keep_going_off(identity)?;
        }
        if !archived {
            ensure!(
                !self.read_chat_deleting(identity),
                "this empty chat is being deleted and cannot be restored"
            );
            self.refuse_restore_during_journal_fold(identity)?;
        }
        let purpose = CrossProcessLockPurpose::WorkspaceArchiveChange;
        match self.claim_workspace_lifecycle(identity, purpose)? {
            Some(lifecycle) => {
                // Applies any older pending request first and consumes a refused Restore (`consume
                // = true`),
                // since this newer press supersedes it (an Archive wins, and a Restore re-checks
                // below).
                self.settle_chat_archive_requests_with(identity, &lifecycle, true)?;
                if !archived {
                    ensure!(
                        !self.read_chat_deleting(identity),
                        "this empty chat is being deleted and cannot be restored"
                    );
                    // Decided under the claim the archive reapers fold under.
                    self.refuse_restore_during_journal_fold(identity)?;
                }
                self.apply_chat_archive_request(identity, request)?;
                // One another window left while this claim was held is newer
                // still. A Restore refused there stays waiting for a reaper,
                // which reports it; this press itself was applied.
                self.settle_chat_archive_requests_with(identity, &lifecycle, false)?;
            }
            None => {
                self.replace_sidecar(&self.archive_request_path(identity), request.contents())?;
                // Re-check claim after writing request in case the holder released before seeing
                // it.
                if let Some(lifecycle) = self.try_claim_workspace_lifecycle(identity, purpose)? {
                    // This press is the newest request. A refused Restore is
                    // consumed and, when it was this press, refused to it.
                    if let Some(refused) =
                        self.settle_chat_archive_requests_with(identity, &lifecycle, true)?
                    {
                        if !archived {
                            self.publish_chat_change(identity);
                            return Err(refused);
                        }
                    }
                }
            }
        }
        self.publish_chat_change(identity);
        Ok(())
    }

    /// Flushes pending archive requests under the held lifecycle claim before releasing it or
    /// checking removal.
    /// Refused Restores during an unfinished journal fold stay pending and return an error so
    /// provider starts stay blocked until an archive reaper consumes and reports them.
    pub fn settle_chat_archive_requests(
        &self,
        identity: &str,
        lifecycle: &WorkspaceLifecycleClaim,
    ) -> Result<()> {
        match self.settle_chat_archive_requests_with(identity, lifecycle, false)? {
            Some(refused) => Err(refused),
            None => Ok(()),
        }
    }

    /// Archive-reaper variant of `settle_chat_archive_requests`: consumes a refused Restore so the
    /// chat
    /// never looks restored, returning the refusal for the reaper to report once its pass finishes.
    pub fn settle_chat_archive_requests_reporting(
        &self,
        identity: &str,
        lifecycle: &WorkspaceLifecycleClaim,
    ) -> Result<Option<anyhow::Error>> {
        self.settle_chat_archive_requests_with(identity, lifecycle, true)
    }

    /// Settle, answering a Restore refused because the chat's provider state
    /// holds an unfinished journal fold: consumed when `consume`, otherwise
    /// left waiting. Neither fails the settling.
    fn settle_chat_archive_requests_with(
        &self,
        identity: &str,
        lifecycle: &WorkspaceLifecycleClaim,
        consume: bool,
    ) -> Result<Option<anyhow::Error>> {
        let refusal = |error: &anyhow::Error| {
            error
                .downcast_ref::<seeddesk_workflow::worktree_storage::catalogs::RestoreRefused>()
                .is_some()
        };
        let mut refused = None;
        let settled = settle_archive_requests(
            &self.directory,
            identity,
            &lifecycle.file,
            |request| match self.apply_chat_archive_request(identity, request) {
                Err(error) if consume && refusal(&error) => {
                    refused = Some(error);
                    Ok(())
                }
                applied => applied,
            },
            |operation| {
                self.fence_sidecar_directory(operation);
                Ok(())
            },
        );
        let refused = refused
            .map(|error| error.context("Restore was not applied, and the chat stays archived"));
        match settled {
            Ok(_) => Ok(refused),
            Err(error) if !consume && refusal(&error) => Ok(Some(error.context(
                "Restore was not applied; it stays waiting until the chat's cleanup reports it",
            ))),
            Err(error) => Err(match refused {
                Some(refused) => anyhow!("{refused:#}; and settling then stopped: {error:#}"),
                None => error,
            }),
        }
    }

    /// Non-blocking window reconciliation: settles pending archive requests only if the lifecycle
    /// claim is free,
    /// catching requests left by a crash or race (active claim holders settle before releasing).
    pub fn settle_chat_archive_requests_if_free(&self, identity: &str) -> Result<bool> {
        if !archive_request_present(&self.directory, identity) {
            return Ok(false);
        }
        let Some(lifecycle) = self.try_claim_workspace_lifecycle(
            identity,
            CrossProcessLockPurpose::WorkspaceArchiveChange,
        )?
        else {
            return Ok(false);
        };
        self.settle_chat_archive_requests(identity, &lifecycle)?;
        Ok(true)
    }

    /// Change the marker as one archive change asks. A restore that reaches a
    /// chat being deleted is dropped: the deletion already decided the chat
    /// goes, and the window never offers Restore for one.
    fn apply_chat_archive_request(&self, identity: &str, request: ArchiveRequest) -> Result<()> {
        let path = self.archived_path(identity);
        match request {
            ArchiveRequest::Archive => self.replace_sidecar(&path, b""),
            ArchiveRequest::Restore if self.read_chat_deleting(identity) => Ok(()),
            // Every way a chat leaves the archive passes here, under the
            // lifecycle claim the archive reapers fold under.
            ArchiveRequest::Restore => self
                .refuse_restore_during_journal_fold(identity)
                .and_then(|()| self.remove_sidecar(&path, "chat archive flag")),
        }?;
        if matches!(request, ArchiveRequest::Archive) {
            self.cancel_pending_child_start_held(identity)?;
        }
        if let Err(error) = crate::workspace::publish_chat_archive_to_agent_view(
            &self.shared_state_directory,
            identity,
        ) {
            let _ = crate::diagnostic_line(format!(
                "mutator_chat_archive_view_failed chat={identity} reason={error:#}\n"
            ));
        }
        Ok(())
    }

    /// Atomically replaces or removes the excuse sidecar so racing windows end with the later state
    /// and never see torn reads.
    /// Takes no lifecycle claim because excuses cannot race worktree removal or restore.
    pub fn write_chat_excuse(&self, identity: &str, excuse: Option<ChatExcuse>) -> Result<()> {
        let path = self.excused_path(identity);
        match excuse {
            Some(excuse) => self.replace_sidecar(&path, &excuse.contents())?,
            None => self.remove_sidecar(&path, "chat attention excuse")?,
        }
        self.publish_chat_change(identity);
        Ok(())
    }

    /// Atomically writes or removes the auto-merge marker so racing windows converge on the later
    /// state.
    /// Takes no lifecycle claim because it does not affect the linked checkout.
    pub fn write_chat_auto_merge(&self, identity: &str, marked: bool) -> Result<()> {
        if marked {
            if let Some(reason) = crate::coordination::quarantine_refusal(self, identity) {
                anyhow::bail!(reason);
            }
        }
        self.write_marker_sidecar(
            identity,
            &self.auto_merge_path(identity),
            marked,
            "chat auto merge mode",
        )
    }

    /// Atomically updates the keep-worktree marker without a lifecycle claim. Because removal reads
    /// it under that claim,
    /// a concurrent write misses an active removal pass, and clearing it on an archived chat leaves
    /// it for the next cleanup.
    pub fn write_chat_keep_worktree(&self, identity: &str, kept: bool) -> Result<()> {
        self.write_marker_sidecar(
            identity,
            &self.keep_worktree_path(identity),
            kept,
            "chat keep-worktree choice",
        )
    }

    /// Atomically updates the subtree-collapsed marker so racing windows converge on the later
    /// state.
    /// Takes no lifecycle claim because it does not affect the linked checkout.
    pub fn write_chat_subtree_collapsed(&self, identity: &str, collapsed: bool) -> Result<()> {
        self.write_marker_sidecar(
            identity,
            &self.subtree_collapsed_path(identity),
            collapsed,
            "folded chat tree",
        )
    }

    /// Writes the archive marker before the deletion marker under one lifecycle claim so a
    /// mid-flight failure
    /// degrades to a recoverable archive without losing the row, and prevents restore/reaper
    /// interleaving.
    pub fn request_empty_chat_deletion(&self, identity: &str) -> Result<()> {
        let purpose = CrossProcessLockPurpose::WorkspaceEmptyChatDeletion;
        let _lifecycle = self
            .claim_workspace_lifecycle(identity, purpose)?
            .ok_or_else(|| self.workspace_lifecycle_contention(identity, purpose))?;
        self.replace_sidecar(&self.archived_path(identity), b"")?;
        // The deletion is the newest decision about this chat, so an archive
        // change still waiting from before it no longer stands.
        for (path, label) in [
            (
                self.archive_request_path(identity),
                "archive request superseded by deletion",
            ),
            (
                self.taken_archive_request_path(identity),
                "archive request superseded by deletion",
            ),
        ] {
            self.remove_sidecar(&path, label)?;
        }
        let published =
            self.replace_sidecar(&self.deleting_path(identity), EMPTY_CHAT_DELETION_PENDING);
        // The archive marker alone already hid the row in every window, so
        // the notice is owed whether or not the deletion marker followed it.
        self.publish_chat_change(identity);
        published
    }

    pub fn order_path(&self, identity: &str) -> PathBuf {
        self.directory
            .join(format!("{identity}{CHAT_ORDER_SUFFIX}"))
    }

    /// Returns the user's sidebar position or `None` if unset; unreadable or malformed sidecars
    /// only lose the arranged place (falling back to creation order), never the chat.
    pub fn read_chat_order(&self, identity: &str) -> Option<u32> {
        let bytes =
            read_owned_sidecar_bytes(&self.order_path(identity), MAX_CHAT_ORDER_FILE_BYTES)?;
        String::from_utf8_lossy(&bytes).trim().parse().ok()
    }

    /// Record where the user dragged this chat. The Mutator itself always
    /// stores a whole arrangement, so this is what a test reaches for when
    /// one chat's recorded place is the whole of what it is about.
    #[cfg(any(test, feature = "test-support"))]
    pub fn write_chat_order(&self, identity: &str, position: u32) -> Result<()> {
        self.write_chat_orders(&[(identity, position)])
            .pop()
            .unwrap_or_else(|| Ok(()))
    }

    /// Atomically replaces each position sidecar (creation order breaks temporary ties, never torn
    /// reads) under one
    /// device fence since the dragging window pauses drawing until done; see
    /// `replace_arrangement_sidecars` for crash cost.
    pub fn write_chat_orders(&self, places: &[(&str, u32)]) -> Vec<Result<()>> {
        let writes: Vec<(PathBuf, Vec<u8>)> = places
            .iter()
            .map(|(identity, position)| {
                (self.order_path(identity), position.to_string().into_bytes())
            })
            .collect();
        let stored = self.replace_arrangement_sidecars(&writes);
        // A rearrangement is one drag that renumbered every chat it passed,
        // so every chat whose position was stored is owed a notice.
        for ((identity, _), stored) in places.iter().zip(stored.iter()) {
            if stored.is_ok() {
                self.publish_chat_change(identity);
            }
        }
        stored
    }

    pub fn group_path(&self, identity: &str) -> PathBuf {
        self.directory
            .join(format!("{identity}{CHAT_GROUP_SUFFIX}"))
    }

    /// Returns the fan-out group identity or `None` if standalone; unreadable or invalid sidecars
    /// only cost the chat its group bracket, never the chat itself.
    pub fn read_chat_group(&self, identity: &str) -> Option<String> {
        let bytes =
            read_owned_sidecar_bytes(&self.group_path(identity), MAX_CHAT_GROUP_FILE_BYTES)?;
        let group = String::from_utf8_lossy(&bytes).trim().to_owned();
        is_chat_identity(&group).then_some(group)
    }

    /// Atomically replaces the group sidecar so concurrent readers never see a torn group
    /// and moving a chat between groups leaves it in exactly one group at every moment.
    pub fn write_chat_group(&self, identity: &str, group: &str) -> Result<()> {
        ensure!(
            is_chat_identity(group),
            "a chat group is named by one 32-hex identity"
        );
        let path = self.group_path(identity);
        let _lifecycle =
            self.claim_retained_chat_write(identity, CrossProcessLockPurpose::WorkspaceChatStarts)?;
        self.replace_sidecar(&path, group.as_bytes())?;
        self.publish_chat_change(identity);
        Ok(())
    }

    /// Take this chat out of whatever group it stands in, so it lists and
    /// moves on its own again. Removing a marker that is not there is
    /// success, exactly as clearing an excuse is.
    pub fn clear_chat_group(&self, identity: &str) -> Result<()> {
        let path = self.group_path(identity);
        let _lifecycle =
            self.claim_retained_chat_write(identity, CrossProcessLockPurpose::WorkspaceChatStarts)?;
        self.remove_sidecar(&path, "chat group")?;
        self.publish_chat_change(identity);
        Ok(())
    }

    pub fn spawned_by_path(&self, identity: &str) -> PathBuf {
        self.directory
            .join(format!("{identity}{CHAT_SPAWNED_BY_SUFFIX}"))
    }

    /// Returns the parent chat that prepared this one, or `None`; unreadable or invalid sidecars
    /// only cost the chat its sidebar thread link, never the chat itself.
    pub fn read_chat_spawned_by(&self, identity: &str) -> Option<String> {
        let bytes = read_owned_sidecar_bytes(
            &self.spawned_by_path(identity),
            MAX_CHAT_SPAWNED_BY_FILE_BYTES,
        )?;
        let parent = String::from_utf8_lossy(&bytes).trim().to_owned();
        (is_chat_identity(&parent) && parent != identity).then_some(parent)
    }

    /// Atomically records the parent chat that prepared this one so readers never see a torn write.
    /// Deliberately has no clear or reparent path because a chat's descent cannot change.
    pub fn write_chat_spawned_by(&self, identity: &str, parent: &str) -> Result<()> {
        ensure!(
            is_chat_identity(parent),
            "a chat's descent is named by the identity of the chat that prepared it"
        );
        ensure!(parent != identity, "a chat cannot have prepared itself");
        let path = self.spawned_by_path(identity);
        let _lifecycle =
            self.claim_retained_chat_write(identity, CrossProcessLockPurpose::WorkspaceChatStarts)?;
        self.replace_sidecar(&path, parent.as_bytes())
    }

    /// Atomically records command-line origin for this chat.
    /// Deliberately has no clear path because a chat's origin cannot stop being true.
    pub fn write_chat_command_line_origin(&self, identity: &str) -> Result<()> {
        let path = self.command_line_origin_path(identity);
        let _lifecycle =
            self.claim_retained_chat_write(identity, CrossProcessLockPurpose::WorkspaceChatStarts)?;
        self.replace_sidecar(&path, COMMAND_LINE_ORIGIN_MARKER.as_bytes())
    }

    /// Returns whether this chat was prepared from the command line; unreadable or unexpected
    /// sidecars
    /// only cost the chat its recorded origin, never the chat itself.
    pub fn read_chat_command_line_origin(&self, identity: &str) -> bool {
        read_owned_sidecar_bytes(
            &self.command_line_origin_path(identity),
            MAX_CHAT_COMMAND_LINE_ORIGIN_FILE_BYTES,
        )
        .is_some_and(|bytes| String::from_utf8_lossy(&bytes).trim() == COMMAND_LINE_ORIGIN_MARKER)
    }

    pub fn command_line_origin_path(&self, identity: &str) -> PathBuf {
        self.directory
            .join(format!("{identity}{CHAT_COMMAND_LINE_ORIGIN_SUFFIX}"))
    }

    pub fn write_chat_command_line_start(&self, identity: &str) -> Result<()> {
        validate_chat_identity(identity)?;
        let _lifecycle =
            self.claim_retained_chat_write(identity, CrossProcessLockPurpose::WorkspaceChatStarts)?;
        self.replace_sidecar(
            &self.command_line_start_path(identity),
            COMMAND_LINE_START_MARKER.as_bytes(),
        )?;
        self.ensure_sidecars_durable()
    }

    /// Atomically consumes the start request under the retained-write claim so exactly one open
    /// window starts the chat.
    /// Files that are not this chat's regular file holding the expected word are ignored and left
    /// in place.
    pub fn take_chat_command_line_start(&self, identity: &str) -> Result<bool> {
        validate_chat_identity(identity)?;
        let _lifecycle =
            self.claim_retained_chat_write(identity, CrossProcessLockPurpose::WorkspaceChatStarts)?;
        let path = self.command_line_start_path(identity);
        match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => {
                return Err(error).context("inspect this chat's command-line start request")
            }
            Ok(_) => {}
        }
        let requested = crate::read_bounded_owned_file(
            &path,
            MAX_CHAT_COMMAND_LINE_ORIGIN_FILE_BYTES,
            "this chat's start request",
        )
        .is_ok_and(|bytes| String::from_utf8_lossy(&bytes).trim() == COMMAND_LINE_START_MARKER);
        if !requested {
            return Ok(false);
        }
        self.remove_sidecar(&path, "spent command-line start request")?;
        self.ensure_sidecars_durable()?;
        Ok(true)
    }

    pub fn command_line_start_path(&self, identity: &str) -> PathBuf {
        self.directory
            .join(format!("{identity}{CHAT_COMMAND_LINE_START_SUFFIX}"))
    }

    /// Record the broker-minted crash incident which prepared this chat. The
    /// marker is both its visible provenance and the idempotency authority for
    /// a helper launch replayed after the store transaction committed.
    pub fn write_chat_application_crash_origin(
        &self,
        identity: &str,
        incident_id: &str,
    ) -> Result<()> {
        self.write_crash_origin(
            self.application_crash_origin_path(identity),
            identity,
            incident_id,
        )
    }

    /// Record the incident of the abandoned appearance which prepared this
    /// chat, with the same role as an application crash's marker.
    pub fn write_chat_appearance_crash_origin(
        &self,
        identity: &str,
        incident_id: &str,
    ) -> Result<()> {
        self.write_crash_origin(
            self.appearance_crash_origin_path(identity),
            identity,
            incident_id,
        )
    }

    /// Record the failed build of an Asset Repository's apps which prepared
    /// this chat, with the same role as an application crash's marker.
    pub fn write_chat_app_build_failure_origin(
        &self,
        identity: &str,
        incident_id: &str,
    ) -> Result<()> {
        self.write_crash_origin(
            self.app_build_failure_origin_path(identity),
            identity,
            incident_id,
        )
    }

    fn write_crash_origin(&self, path: PathBuf, identity: &str, incident_id: &str) -> Result<()> {
        seeddesk_core::application_crash::validate_incident_id(incident_id)?;
        let _lifecycle =
            self.claim_retained_chat_write(identity, CrossProcessLockPurpose::WorkspaceChatStarts)?;
        self.replace_sidecar(&path, incident_id.as_bytes())
    }

    /// The exact crash incident which prepared a chat, or none when its small
    /// decoration is absent or malformed. Losing this marker may cost
    /// deduplication, never the chat itself.
    pub fn read_chat_application_crash_origin(&self, identity: &str) -> Option<String> {
        Self::read_crash_origin(&self.application_crash_origin_path(identity))
    }

    pub fn read_chat_appearance_crash_origin(&self, identity: &str) -> Option<String> {
        Self::read_crash_origin(&self.appearance_crash_origin_path(identity))
    }

    pub fn read_chat_app_build_failure_origin(&self, identity: &str) -> Option<String> {
        Self::read_crash_origin(&self.app_build_failure_origin_path(identity))
    }

    fn read_crash_origin(path: &Path) -> Option<String> {
        let bytes = read_owned_sidecar_bytes(path, MAX_CHAT_APPLICATION_CRASH_ORIGIN_FILE_BYTES)?;
        let incident = String::from_utf8(bytes).ok()?;
        let incident = incident.trim();
        seeddesk_core::application_crash::validate_incident_id(incident)
            .ok()
            .map(|()| incident.to_owned())
    }

    pub fn application_crash_origin_path(&self, identity: &str) -> PathBuf {
        self.directory
            .join(format!("{identity}{CHAT_APPLICATION_CRASH_ORIGIN_SUFFIX}"))
    }

    pub fn appearance_crash_origin_path(&self, identity: &str) -> PathBuf {
        self.directory
            .join(format!("{identity}{CHAT_APPEARANCE_CRASH_ORIGIN_SUFFIX}"))
    }

    pub fn app_build_failure_origin_path(&self, identity: &str) -> PathBuf {
        self.directory
            .join(format!("{identity}{CHAT_APP_BUILD_FAILURE_ORIGIN_SUFFIX}"))
    }

    /// Record that this chat's first turn is a program, and on which exact
    /// commit that program may run.
    pub fn write_chat_scripted_turn(
        &self,
        identity: &str,
        record: &ScriptedTurnRecord,
    ) -> Result<()> {
        validate_chat_identity(identity)?;
        let encoded =
            serde_json::to_vec(record).context("encode this chat's scripted first turn")?;
        ensure!(
            encoded.len() as u64 <= MAX_CHAT_SCRIPTED_TURN_FILE_BYTES,
            "the scripted first turn exceeds its record size"
        );
        let _lifecycle =
            self.claim_retained_chat_write(identity, CrossProcessLockPurpose::WorkspaceChatStarts)?;
        self.replace_sidecar(&self.scripted_turn_path(identity), &encoded)?;
        self.ensure_sidecars_durable()
    }

    /// Returns the pending scripted first-turn program, or `None` when absent. Unreadable records
    /// must error
    /// rather than return `None` so a scripted chat never hands its program opening to a model as
    /// user input.
    pub fn read_chat_scripted_turn(&self, identity: &str) -> Result<Option<ScriptedTurnRecord>> {
        validate_chat_identity(identity)?;
        let path = self.scripted_turn_path(identity);
        match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("inspect this chat's scripted first turn {}", path.display())
                })
            }
            Ok(metadata) => ensure!(
                metadata.is_file() && metadata.uid() == unsafe { libc::geteuid() },
                "this chat's scripted first turn is not its own regular file"
            ),
        }
        let bytes = crate::read_bounded_owned_file(
            &path,
            MAX_CHAT_SCRIPTED_TURN_FILE_BYTES,
            "this chat's scripted first turn",
        )?;
        let record: ScriptedTurnRecord =
            serde_json::from_slice(&bytes).context("read this chat's scripted first turn")?;
        ensure!(
            record.schema == SCRIPTED_TURN_SCHEMA,
            "this chat's scripted first turn was written by another version"
        );
        Ok(Some(record))
    }

    pub fn clear_chat_scripted_turn(&self, identity: &str) -> Result<()> {
        validate_chat_identity(identity)?;
        let _lifecycle =
            self.claim_retained_chat_write(identity, CrossProcessLockPurpose::WorkspaceChatStarts)?;
        self.clear_chat_scripted_turn_held(identity, &_lifecycle)
    }

    pub fn clear_chat_scripted_turn_held(
        &self,
        identity: &str,
        _claim: &WorkspaceLifecycleClaim,
    ) -> Result<()> {
        validate_chat_identity(identity)?;
        self.remove_sidecar(
            &self.scripted_turn_path(identity),
            "spent scripted first turn",
        )?;
        self.ensure_sidecars_durable()
    }

    pub fn scripted_turn_path(&self, identity: &str) -> PathBuf {
        self.directory
            .join(format!("{identity}{CHAT_SCRIPTED_TURN_SUFFIX}"))
    }

    pub fn startup_refusal_path(&self, identity: &str) -> PathBuf {
        self.directory
            .join(format!("{identity}{CHAT_STARTUP_REFUSAL_SUFFIX}"))
    }

    pub fn write_chat_startup_refusal(
        &self,
        identity: &str,
        reason: ChatStartupRefusalReason,
        detail: Option<String>,
        at_unix_ms: u64,
    ) -> Result<()> {
        validate_chat_identity(identity)?;
        let encoded = serde_json::to_vec(&ChatStartupRefusal {
            schema: CHAT_STARTUP_REFUSAL_SCHEMA,
            reason,
            detail,
            at_unix_ms,
        })
        .context("encode this chat's startup refusal")?;
        self.replace_sidecar(&self.startup_refusal_path(identity), &encoded)
    }

    /// Returns the last startup refusal only if written by this version; anything else reads as
    /// `None`
    /// so a misread refusal never stops a startable chat from retrying.
    pub fn read_chat_startup_refusal(&self, identity: &str) -> Option<ChatStartupRefusal> {
        validate_chat_identity(identity).ok()?;
        let bytes = read_bounded_owned_file(
            &self.startup_refusal_path(identity),
            MAX_CHAT_STARTUP_REFUSAL_FILE_BYTES,
            "this chat's startup refusal",
        )
        .ok()?;
        serde_json::from_slice::<ChatStartupRefusal>(&bytes)
            .ok()
            .filter(|refusal| refusal.schema == CHAT_STARTUP_REFUSAL_SCHEMA)
    }

    pub fn clear_chat_startup_refusal(&self, identity: &str) -> Result<()> {
        validate_chat_identity(identity)?;
        let path = self.startup_refusal_path(identity);
        if fs::symlink_metadata(&path).is_err() {
            return Ok(());
        }
        self.remove_sidecar(&path, "spent chat startup refusal")
    }

    pub fn workspace_materialized_path(&self, identity: &str) -> PathBuf {
        self.directory
            .join(format!("{identity}{CHAT_WORKSPACE_MATERIALIZED_SUFFIX}"))
    }

    /// Do not treat a corrupt marker as absent, or a lost branch could be recreated from base.
    pub fn read_chat_workspace_materialized(&self, identity: &str) -> Result<bool> {
        validate_chat_identity(identity)?;
        let path = self.workspace_materialized_path(identity);
        match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("inspect chat workspace marker {}", path.display()))
            }
            Ok(_) => {}
        }
        let bytes = read_bounded_owned_file(
            &path,
            CHAT_WORKSPACE_MATERIALIZED_MARKER.len() as u64,
            "chat workspace materialization marker",
        )?;
        ensure!(
            bytes == CHAT_WORKSPACE_MATERIALIZED_MARKER,
            "chat workspace materialization marker has unexpected contents"
        );
        Ok(true)
    }

    /// Permanently records that the chat's first checkout completed; the owning host must call this
    /// before starting a provider, ordered before provider admission by the caller's directory
    /// fence.
    pub fn write_chat_workspace_materialized(&self, identity: &str) -> Result<()> {
        validate_chat_identity(identity)?;
        self.replace_sidecar(
            &self.workspace_materialized_path(identity),
            CHAT_WORKSPACE_MATERIALIZED_MARKER,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;

    #[test]
    fn chat_names_round_trip_through_the_store_and_clear_back() {
        let (_temporary, store) = test_chat_store();
        let uuid = "00000000000000000000000000000001";
        assert_eq!(store.read_chat_name(uuid), None);
        store.write_chat_name(uuid, "Menu bar work").unwrap();
        assert_eq!(store.read_chat_name(uuid), Some("Menu bar work".to_owned()));
        store.write_chat_name(uuid, "Lock curtain").unwrap();
        assert_eq!(store.read_chat_name(uuid), Some("Lock curtain".to_owned()));
        store.write_chat_name(uuid, "").unwrap();
        assert_eq!(store.read_chat_name(uuid), None);
        assert!(!store.name_path(uuid).exists());
        store.write_chat_name(uuid, "").unwrap();
        // A hand-mangled sidecar reads as its sanitized bounded slice, never
        // as an error that would take the chat down.
        seeddesk_atomic_file::write(
            store.name_path(uuid),
            b"padded name \n with a second line\n",
        )
        .unwrap();
        assert_eq!(
            store.read_chat_name(uuid),
            Some("padded name with a second line".to_owned())
        );
        seeddesk_atomic_file::write(store.name_path(uuid), vec![b'y'; 8192]).unwrap();
        assert_eq!(
            store.read_chat_name(uuid).unwrap().chars().count(),
            CHAT_NAME_MAX_CHARACTERS
        );
        seeddesk_atomic_file::write(store.name_path(uuid), b" \t \n").unwrap();
        assert_eq!(store.read_chat_name(uuid), None);
    }
    #[test]
    fn retained_writes_cancel_only_the_reversible_deletion_phase() {
        let (_temporary, store) = test_chat_store();
        let identity = "00000000000000000000000000000011";
        store
            .create_recorder(&test_created_record(identity, 1))
            .unwrap();
        store.request_empty_chat_deletion(identity).unwrap();

        store
            .write_chat_prepared(identity, &["keep this opening".to_owned()])
            .unwrap();
        assert!(!store.read_chat_deleting(identity));
        assert_eq!(
            store.read_chat_prepared(identity),
            vec!["keep this opening".to_owned()]
        );

        store.request_empty_chat_deletion(identity).unwrap();
        store
            .replace_sidecar(
                &store.deleting_path(identity),
                EMPTY_CHAT_DELETION_COMMITTED,
            )
            .unwrap();
        assert!(store
            .write_chat_name(identity, "too late to rename")
            .is_err());
        assert!(store.read_chat_name(identity).is_none());
        assert_eq!(
            store.read_empty_chat_deletion_state(identity),
            Some(EmptyChatDeletionState::Committed)
        );
    }
}
