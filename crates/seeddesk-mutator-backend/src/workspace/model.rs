//! Core workspace identities and deferred materialization plans.

use std::path::PathBuf;

/// Canonical name passed to open_worktree and used as its workspace subdirectory; all other
/// accepted repo names are user-configured asset repositories in super::app_worktrees.
pub const SEEDDESK_REPOSITORY_NAME: &str = "SeedDesk";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkspaceLayout {
    /// The recorded directory is the chat's SeedDesk worktree, created when
    /// the chat first started. Every chat created before workspaces keeps it.
    Worktree,
    /// The recorded directory is the chat's workspace: the agent's working
    /// directory, holding only a generated instructions file until the chat
    /// opens a worktree, which then lives at `<workspace>/SeedDesk`.
    Workspace,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatWorkspace {
    /// The chat's globally unique 32-hex-digit identity, embedded in its
    /// branch and its durable chat log. Numeric chat IDs restart with every
    /// Mutator process; this UUID never collides across windows or restarts.
    pub identity: String,
    pub canonical_root: PathBuf,
    /// The chat's SeedDesk worktree. In the worktree layout it is also the
    /// chat's directory; in the workspace layout it is `<directory>/SeedDesk`,
    /// which exists only once the chat opened it ([`Self::worktree_open`]).
    pub path: PathBuf,
    /// The chat's own directory in its worktree storage, which its header
    /// records and which is the agent's working directory: the worktree
    /// itself in the worktree layout, the workspace in the workspace layout.
    pub directory: PathBuf,
    pub layout: WorkspaceLayout,
    /// Whether `path` holds this chat's worktree. Always true in the worktree
    /// layout; in the workspace layout, true from the moment the chat opened
    /// its SeedDesk worktree.
    pub(super) worktree_open: bool,
    pub common_git_directory: PathBuf,
    /// The worktree's private Git administration directory. A workspace chat
    /// creates it before its worktree exists, so the build broker's endpoints
    /// and the agent's narrow Git grants have a fixed home from the start.
    pub private_git_directory: PathBuf,
    pub private_state_directory: PathBuf,
    pub(super) worktree_git_pointer: Vec<u8>,
    pub(super) common_directory_pointer: Vec<u8>,
    pub(super) worktree_directory_pointer: Vec<u8>,
    /// Broker-owned build proof outside every workspace sandbox (durable across restarts); holds
    /// full outputs for complete builds or receipts/VM-composed deltas for app-only gates.
    pub build_proof_path: PathBuf,
    /// Broker-owned diagnostic bundle, physically separate from acceptance.
    pub vm_lab_path: PathBuf,
    /// Broker-owned complete canonical runtime copied when the chat is made.
    /// It is never acceptance for a later revision by itself; an app-only gate
    /// may combine it with that revision's accepted app delta.
    pub vm_baseline_path: PathBuf,
    pub branch: String,
    /// Comparison base for the chat: recorded in the header at creation for unopened workspaces,
    /// with the actual starting commit recorded once the worktree opens.
    pub base_branch: String,
    pub base_oid: String,
    /// The worktrees this chat has open in asset repositories, each at
    /// `<directory>/<name>` on the chat's own branch in that repository's
    /// clone (`super::app_worktrees`). Only a workspace chat has any.
    pub app_worktrees: Vec<super::app_worktrees::AppWorktree>,
}

impl ChatWorkspace {
    /// Whether this chat's SeedDesk worktree exists to work on. Everything
    /// that reads or changes the worktree asks this first and, when it is
    /// false, says plainly that the chat has not opened one.
    pub fn has_worktree(&self) -> bool {
        self.worktree_open
    }

    /// The identity of the chat this one is a child of, or `None` for a chat
    /// whose work goes to canonical itself ([`parent_chat_of`]).
    pub fn parent_chat(&self) -> Option<&str> {
        parent_chat_of(&self.base_branch)
    }
}

/// Extracts parent chat identity from base_branch; canonical and repair branches can never match
/// mutator/<identity>/chat-<n>, making base_branch the single non-divergent source of truth.
pub fn parent_chat_of(base_branch: &str) -> Option<&str> {
    crate::chat_identity_in_proposal(base_branch)
}

/// Returns the canonical Git ref for accounting imported work; child chats use main-worktree/HEAD
/// (reachable inside sandboxes) because canonical advances independently of their parent.
pub fn accounted_canonical_reference(base_branch: &str) -> String {
    if parent_chat_of(base_branch).is_some() {
        "main-worktree/HEAD".to_owned()
    } else {
        format!("refs/heads/{base_branch}")
    }
}

/// The canonical history an offer's classification may ask about.
///
/// The base of an ordinary chat's range is already the newest commit the chat
/// shares with canonical, so canonical needs no second say, and the merge
/// manager gives it none. Only a child chat, whose base comes from its
/// parent's branch and which never offers to the manager, still needs
/// canonical's history. The Changes card, which counts from where the chat
/// began, uses [`accounted_canonical_reference`].
pub fn class_canonical_reference(base_branch: &str) -> Option<String> {
    parent_chat_of(base_branch)
        .is_some()
        .then(|| accounted_canonical_reference(base_branch))
}

/// What every feature that needs the chat's SeedDesk worktree says while the
/// chat has none.
pub const NO_WORKTREE_SENTENCE: &str =
    "This chat has no SeedDesk worktree yet. Its agent opens one with the open_worktree tool \
     when the work needs it.";

pub const NO_WORKTREE_TO_MERGE_INTO: &str =
    "This chat has no SeedDesk worktree to merge into yet. When its agent opens one, it starts \
     at canonical's newest commit.";

/// Immutable pre-materialization worktree plan published with new/prepared chat transcripts; avoids
/// allocating Git branches, checkouts, proofs, or VM baselines until claimed by a host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlannedChatWorkspace {
    pub identity: String,
    pub path: PathBuf,
    pub branch: String,
    pub base_branch: String,
    pub base_oid: String,
}
