//! The files and folders one chat's agent may read, or read and write,
//! besides its own workspace and the read-only directories every chat gets
//! from the Mutator's settings.
//!
//! The person adds and removes them on the chat's Settings card, and a
//! coordinator may hand a child some of its own when it starts it
//! (`spawn_child`'s `path_access`). Either way they are stored as
//! `<identity>.path-access-v1` beside the chat, which no agent sandbox can
//! reach, so no agent gives itself access. A child's entries a coordinator
//! handed it stay bounded by that coordinator's own access each time the
//! child's agent starts ([`ChatStore::effective_path_access`]): what the
//! person takes from the parent, the child loses with it.
//!
//! The chat's sandbox binds each entry at its own path from a descriptor
//! opened when the agent starts (`workspace/sandbox.rs`), and the chat's
//! host starts the agent again on the same conversation whenever what it
//! would bind changes (`host/runtime/subagent_limits.rs`).

use super::*;
use crate::{is_chat_identity, validate_chat_identity};
use anyhow::{bail, ensure, Context, Result};
use seeddesk_core::lock_diagnostics::CrossProcessLockPurpose;
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    ffi::{OsStr, OsString},
    fs, io,
    path::{Component, Path, PathBuf},
};

/// How many files and folders one chat may be given. Each is one bind and
/// one descriptor at every start of its agent.
pub const MAX_CHAT_PATH_GRANTS: usize = 64;
/// The longest path an entry may name, which is the host's own limit.
pub const MAX_CHAT_PATH_GRANT_BYTES: usize = 4096;
/// How deep a chain of coordinators handing their access on is followed.
/// Deeper trees are not built; a chain this long that still names a parent
/// gives the child nothing rather than reading on.
const MAX_PATH_ACCESS_PARENT_DEPTH: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PathAccess {
    Read,
    ReadWrite,
}

impl PathAccess {
    /// How an agent's instructions and tools name it.
    pub fn key(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::ReadWrite => "read_write",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        match key {
            "read" => Some(Self::Read),
            "read_write" => Some(Self::ReadWrite),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PathKind {
    Directory,
    File,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PathGrantSetter {
    Person,
    /// The coordinator chat that started this one, which can give no more
    /// than it has itself.
    Parent {
        chat: String,
    },
}

/// One file or folder a chat's agent may use, at the same path it has on
/// the host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PathGrant {
    pub path: PathBuf,
    pub kind: PathKind,
    pub access: PathAccess,
    pub granted_by: PathGrantSetter,
}

/// Every extra file and folder one chat's agent may use, in the order they
/// were added.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatPathAccess {
    pub grants: Vec<PathGrant>,
}

impl ChatPathAccess {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.grants.len() <= MAX_CHAT_PATH_GRANTS,
            "A chat can be given at most {MAX_CHAT_PATH_GRANTS} files and folders."
        );
        for (index, grant) in self.grants.iter().enumerate() {
            validate_stored_grant_path(&grant.path)?;
            ensure!(
                !self.grants[..index]
                    .iter()
                    .any(|earlier| earlier.path == grant.path),
                "{} is listed more than once.",
                grant.path.display()
            );
            if let PathGrantSetter::Parent { chat } = &grant.granted_by {
                ensure!(
                    is_chat_identity(chat),
                    "An entry names the chat that gave it in a form no Mutator writes."
                );
            }
        }
        Ok(())
    }

    pub fn grant(&self, path: &Path) -> Option<&PathGrant> {
        self.grants.iter().find(|grant| grant.path == path)
    }
}

/// A stored path has the exact form [`resolve_chat_path_grant`] gives:
/// absolute, without `.` or `..`, readable text with no control characters,
/// and no longer than the host allows.
fn validate_stored_grant_path(path: &Path) -> Result<()> {
    let text = path
        .to_str()
        .context("A file or folder a chat is given must be named in UTF-8.")?;
    ensure!(
        text.len() <= MAX_CHAT_PATH_GRANT_BYTES,
        "A file or folder a chat is given must be named in at most {MAX_CHAT_PATH_GRANT_BYTES} bytes."
    );
    ensure!(
        !text.chars().any(char::is_control),
        "A file or folder a chat is given must not have control characters in its name."
    );
    // Comparing against rebuilt PathBuf catches ., //, and trailing / that components() normalizes
    // away.
    ensure!(
        path.is_absolute()
            && path.parent().is_some()
            && path
                .components()
                .all(|part| matches!(part, Component::RootDir | Component::Normal(_)))
            && path.components().collect::<PathBuf>().as_os_str() == path.as_os_str(),
        "{} is not a complete absolute path.",
        path.display()
    );
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PathAccessChange {
    /// Give the chat `grant`, replacing an entry it already has for the
    /// same path.
    Add(PathGrant),
    /// Let the chat do `access` with the entry for `path`. The entry is the
    /// person's from then on.
    SetAccess {
        path: PathBuf,
        access: PathAccess,
    },
    Remove {
        path: PathBuf,
    },
}

impl PathAccessChange {
    pub fn widens(&self) -> bool {
        !matches!(self, Self::Remove { .. })
    }
}

impl ValidatedSidecar for ChatPathAccess {
    const SUFFIX: &'static str = ".path-access-v1";
    /// Every entry at its longest, with its other fields.
    const MAX_BYTES: u64 = (MAX_CHAT_PATH_GRANTS * (MAX_CHAT_PATH_GRANT_BYTES + 256)) as u64;
    const REMOVE_LABEL: &'static str = "extra file and folder access";

    fn validate_sidecar(&self) -> Result<()> {
        self.validate()
    }

    fn oversize_error() -> String {
        "The list of extra files and folders is too large to save.".to_owned()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffectivePathGrant {
    pub path: PathBuf,
    pub kind: PathKind,
    pub requested: PathAccess,
    /// What the agent gets: the requested access, or less while the
    /// coordinator that gave it has less itself, or nothing at all while
    /// that coordinator has none.
    pub access: Option<PathAccess>,
}

impl ChatStore {
    pub fn path_access_path(&self, identity: &str) -> PathBuf {
        self.validated_sidecar_path::<ChatPathAccess>(identity)
    }

    pub fn read_path_access(&self, identity: &str) -> Result<ChatPathAccess> {
        Ok(self.read_validated_sidecar(identity)?.unwrap_or_default())
    }

    /// Replace the chat's whole list, as a coordinator does for a child it
    /// is starting before anything can read the child.
    pub fn write_path_access(&self, identity: &str, access: &ChatPathAccess) -> Result<()> {
        self.write_validated_sidecar(identity, access, true)
    }

    /// Make one change to the chat's entries under its lifecycle claim, so
    /// two windows changing different entries at once both land, and answer
    /// the list it leaves.
    pub fn change_path_access(
        &self,
        identity: &str,
        change: &PathAccessChange,
    ) -> Result<ChatPathAccess> {
        validate_chat_identity(identity)?;
        if change.widens() {
            if let Some(reason) = crate::coordination::quarantine_refusal(self, identity) {
                bail!(reason);
            }
        }
        let _lifecycle = self.claim_retained_chat_write(
            identity,
            CrossProcessLockPurpose::WorkspaceCoordinatorSetting,
        )?;
        // Taking an entry away never depends on reading the rest: a list
        // nobody can read gives nothing, and the change leaves that empty.
        let stored = match self.read_path_access(identity) {
            Ok(stored) => stored,
            Err(_) if !change.widens() => ChatPathAccess::default(),
            Err(error) => return Err(error),
        };
        let mut changed = stored.clone();
        match change {
            PathAccessChange::Add(grant) => {
                match changed
                    .grants
                    .iter_mut()
                    .find(|entry| entry.path == grant.path)
                {
                    Some(entry) => *entry = grant.clone(),
                    None => {
                        ensure!(
                            changed.grants.len() < MAX_CHAT_PATH_GRANTS,
                            "This chat already has {MAX_CHAT_PATH_GRANTS} files and folders; \
                             remove one first."
                        );
                        changed.grants.push(grant.clone());
                    }
                }
            }
            PathAccessChange::SetAccess { path, access } => {
                let entry = changed
                    .grants
                    .iter_mut()
                    .find(|entry| &entry.path == path)
                    .with_context(|| {
                        format!("This chat has no entry for {} any more.", path.display())
                    })?;
                entry.access = *access;
                entry.granted_by = PathGrantSetter::Person;
            }
            PathAccessChange::Remove { path } => {
                changed.grants.retain(|entry| &entry.path != path);
            }
        }
        changed.validate()?;
        if changed == stored && self.path_access_path(identity).exists() {
            return Ok(changed);
        }
        if changed.grants.is_empty() {
            self.clear_validated_sidecar::<ChatPathAccess>(identity, true)?;
        } else {
            self.write_validated_sidecar(identity, &changed, true)?;
        }
        Ok(changed)
    }

    /// Every entry of the chat as its agent receives it when it starts now:
    /// an entry the person gave as stored, and one a coordinator gave
    /// bounded by what that coordinator receives itself.
    pub fn effective_path_access(&self, identity: &str) -> Result<Vec<EffectivePathGrant>> {
        self.effective_path_access_at(identity, 0)
    }

    fn effective_path_access_at(
        &self,
        identity: &str,
        depth: usize,
    ) -> Result<Vec<EffectivePathGrant>> {
        let stored = self.read_path_access(identity)?;
        let mut parents: Vec<(String, Option<Vec<EffectivePathGrant>>)> = Vec::new();
        let mut effective = Vec::with_capacity(stored.grants.len());
        for grant in &stored.grants {
            let access = match &grant.granted_by {
                PathGrantSetter::Person => Some(grant.access),
                PathGrantSetter::Parent { chat } => {
                    if !parents.iter().any(|(parent, _)| parent == chat) {
                        // A parent whose own entries cannot be read, or a
                        // chain too deep to follow, gives nothing.
                        let read = (depth < MAX_PATH_ACCESS_PARENT_DEPTH && chat != identity)
                            .then(|| self.effective_path_access_at(chat, depth + 1).ok())
                            .flatten();
                        parents.push((chat.clone(), read));
                    }
                    let parent = parents
                        .iter()
                        .find(|(parent, _)| parent == chat)
                        .and_then(|(_, grants)| grants.as_deref())
                        .unwrap_or_default();
                    effective_access_within(parent, &grant.path)
                        .map(|bound| bound.min(grant.access))
                }
            };
            effective.push(EffectivePathGrant {
                path: grant.path.clone(),
                kind: grant.kind,
                requested: grant.access,
                access,
            });
        }
        Ok(effective)
    }
}

/// Effective access for everything at `path`: the innermost enclosing grant decides, lowered by any
/// more restrictive grant inside `path` so a child cannot exceed its coordinator.
pub fn effective_access_within(grants: &[EffectivePathGrant], path: &Path) -> Option<PathAccess> {
    let mut best_depth: Option<usize> = None;
    let mut held: Option<PathAccess> = None;
    for grant in grants {
        let Some(access) = grant.access else {
            continue;
        };
        if grant.path == path
            || (grant.kind == PathKind::Directory && path.starts_with(&grant.path))
        {
            let depth = grant.path.components().count();
            match best_depth {
                None => {
                    best_depth = Some(depth);
                    held = Some(access);
                }
                Some(current) if depth > current => {
                    best_depth = Some(depth);
                    held = Some(access);
                }
                Some(current) if depth == current => {
                    held = held.map(|existing| existing.min(access));
                }
                Some(_) => {}
            }
        }
    }
    let held = held?;
    let inside_min = grants
        .iter()
        .filter_map(|grant| {
            let access = grant.access?;
            (grant.path != path && grant.path.starts_with(path)).then_some(access)
        })
        .min();
    Some(match inside_min {
        Some(inner) => held.min(inner),
        None => held,
    })
}

/// Below `$HOME`: what no chat may change, whatever the person allows it to
/// read. Keys and passwords, every file the host runs or reads as
/// configuration without asking (shell startup files, programs on the
/// person's `PATH`, Git's settings, autostart entries, user services), Rust's
/// `.cargo` and `.rustup` (which every chat sandbox reads by name and
/// SeedDesk's builds use outside every sandbox), `.cache/seeddesk` (which
/// holds programs built outside every sandbox and the crate standing table
/// every dependency check reads), SeedDesk's own configuration, data and
/// state (each `seeddesk` entry also covers every `seeddesk-` neighbour in
/// the same folder), and SDScheduler's own `.config/sdscheduler` and
/// `.local/state/sdscheduler` (its settings, proofs and logs).
const NEVER_WRITABLE_IN_HOME: &[&str] = &[
    ".ssh",
    ".gnupg",
    ".password-store",
    ".pki",
    ".local/share/keyrings",
    ".netrc",
    ".git-credentials",
    ".gitconfig",
    ".config/git",
    ".bashrc",
    ".bash_profile",
    ".bash_login",
    ".bash_logout",
    ".profile",
    ".zshrc",
    ".zprofile",
    ".zshenv",
    ".zlogin",
    ".xprofile",
    ".xinitrc",
    ".pam_environment",
    "bin",
    ".local/bin",
    ".config/autostart",
    ".config/systemd",
    ".config/environment.d",
    ".config/seeddesk",
    ".local/share/seeddesk",
    ".local/state/seeddesk",
    ".cargo",
    ".rustup",
    ".cache/seeddesk",
    ".config/sdscheduler",
    ".local/state/sdscheduler",
];

/// Homes the person can move with a variable, and what each replaces below `$HOME`.
const MOVABLE_HOMES: &[(&str, &str)] = &[
    ("XDG_CONFIG_HOME", ".config"),
    ("XDG_DATA_HOME", ".local/share"),
    ("XDG_STATE_HOME", ".local/state"),
    ("XDG_CACHE_HOME", ".cache"),
    ("CARGO_HOME", ".cargo"),
    ("RUSTUP_HOME", ".rustup"),
    ("NVM_DIR", ".nvm"),
];

fn is_too_broad(candidate: &Path, homes: &[PathBuf]) -> bool {
    !candidate.is_absolute()
        || candidate == Path::new("/")
        || homes
            .iter()
            .any(|home| candidate == home || home.starts_with(candidate))
}

/// The first refused place below `homes` or a moved home from `MOVABLE_HOMES`
/// that `path` overlaps, or the `seeddesk-` neighbour that `path` is or lies
/// in. Reads nothing from the disk.
fn never_writable_place(
    path: &Path,
    homes: &[PathBuf],
    variable: impl Fn(&str) -> Option<OsString>,
) -> Option<PathBuf> {
    let mut places = Vec::new();
    for home in homes {
        for name in NEVER_WRITABLE_IN_HOME {
            places.push(home.join(name));
        }
    }
    for (var, home_relative) in MOVABLE_HOMES {
        let Some(base) = variable(var)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
        else {
            continue;
        };
        if !base.is_absolute() {
            continue;
        }
        for name in NEVER_WRITABLE_IN_HOME {
            let Ok(rest) = Path::new(name).strip_prefix(home_relative) else {
                continue;
            };
            let candidate = if rest.as_os_str().is_empty() {
                base.clone()
            } else {
                base.join(rest)
            };
            if !is_too_broad(&candidate, homes) {
                places.push(candidate);
            }
        }
    }
    for protected in places {
        if is_too_broad(&protected, homes) {
            continue;
        }
        if paths_overlap(path, &protected) {
            return Some(protected);
        }
        if protected.file_name() == Some(OsStr::new("seeddesk")) {
            if let Some(parent) = protected.parent() {
                if let Ok(rest) = path.strip_prefix(parent) {
                    if let Some(Component::Normal(first)) = rest.components().next() {
                        if first.as_encoded_bytes().starts_with(b"seeddesk-") {
                            return Some(parent.join(first));
                        }
                    }
                }
            }
        }
    }
    None
}

/// Refuse `path` where no chat may be given it with `access`.
///
/// Calls [`refuse_hidden_mutator_paths`] for the shared list of places refused
/// for any access, and adds only the read-and-write refusal for keys,
/// passwords, Rust tool folders, SeedDesk and SDScheduler folders, and files
/// the host runs or reads without asking (`NEVER_WRITABLE_IN_HOME`, plus
/// `MOVABLE_HOMES` relocations and `seeddesk-` neighbours). A folder holding
/// any of them is refused like the thing itself.
pub fn refuse_chat_path_grant(
    path: &Path,
    access: PathAccess,
    canonical_root: &Path,
    common_git_directory: &Path,
) -> Result<()> {
    refuse_hidden_mutator_paths(path, canonical_root, common_git_directory)?;
    if access == PathAccess::ReadWrite {
        let homes = super::named_and_resolved_homes()?;
        if let Some(protected) = never_writable_place(path, &homes, |name| std::env::var_os(name)) {
            bail!(
                "{} can only be shared for reading: {} holds keys, passwords, settings or \
                 programs that the computer, SeedDesk or other chats use without asking.",
                path.display(),
                protected.display()
            );
        }
    }
    Ok(())
}

/// Why switching a chat's path entry to Read & write asks the person first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathWriteQuestion {
    /// The symbolic link that leads to the entry's place, when a settings link
    /// is why the question is asked.
    pub link: Option<PathBuf>,
}

/// Ask whether switching `path` to Read & write should raise a confirmation
/// question for the person before saving.
///
/// Checks hidden home entries and `~/snap` by name, places named by the
/// computer's setup (`MOVABLE_HOMES`, `CERTIFICATE_VARIABLES`, and the three
/// agent installations) as named and as resolved, and symbolic links in the
/// settings places read automatically by the host or every chat.
///
/// Links directly in `~/.local/bin`, `~/bin` and `<data>/applications` are
/// deliberately not looked at: they run only when the person starts them, and
/// they are how ordinary projects put a program or a menu entry in place, so
/// such a project must neither be refused nor ask. The three agent programs
/// are the exception and are checked from `agents`, because SeedDesk starts
/// them itself.
pub fn chat_path_write_question(
    path: &Path,
    agents: &crate::AgentExecutables,
) -> Result<Option<PathWriteQuestion>> {
    let homes = super::named_and_resolved_homes()?;
    let mut programs = Vec::new();
    for home in &homes {
        for backend in crate::Backend::ALL {
            programs.extend(crate::provider_installation_paths(
                home,
                agents.path(backend),
            ));
        }
    }
    Ok(path_write_question_in(path, &homes, &programs, |name| {
        std::env::var_os(name)
    }))
}

fn overlaps_named_or_resolved(path: &Path, candidate: &Path, homes: &[PathBuf]) -> bool {
    if !candidate.is_absolute() {
        return false;
    }
    if !is_too_broad(candidate, homes) && paths_overlap(path, candidate) {
        return true;
    }
    if let Ok(resolved) = fs::canonicalize(candidate) {
        if !is_too_broad(&resolved, homes) && paths_overlap(path, &resolved) {
            return true;
        }
    }
    false
}

fn check_settings_link(
    candidate: &Path,
    path: &Path,
    homes: &[PathBuf],
) -> Option<PathWriteQuestion> {
    let metadata = fs::symlink_metadata(candidate).ok()?;
    if !metadata.file_type().is_symlink() {
        return None;
    }
    let target = fs::canonicalize(candidate).ok()?;
    if !is_too_broad(&target, homes) && paths_overlap(path, &target) {
        return Some(PathWriteQuestion {
            link: Some(candidate.to_path_buf()),
        });
    }
    None
}

fn check_directory_entry_links(
    directory: &Path,
    path: &Path,
    homes: &[PathBuf],
    only_hidden: bool,
    recurse_one_level: bool,
) -> Option<PathWriteQuestion> {
    let Ok(read_dir) = fs::read_dir(directory) else {
        return None;
    };
    let mut entries = Vec::new();
    for entry in read_dir {
        let Ok(entry) = entry else {
            continue;
        };
        if only_hidden && !entry.file_name().as_encoded_bytes().starts_with(b".") {
            continue;
        }
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        entries.push((entry.path(), file_type));
    }
    entries.sort_by(|first, second| first.0.cmp(&second.0));
    for (entry_path, file_type) in entries {
        if file_type.is_symlink() {
            if let Ok(target) = fs::canonicalize(&entry_path) {
                if !is_too_broad(&target, homes) && paths_overlap(path, &target) {
                    return Some(PathWriteQuestion {
                        link: Some(entry_path),
                    });
                }
            }
        } else if recurse_one_level && file_type.is_dir() {
            if let Some(question) =
                check_directory_entry_links(&entry_path, path, homes, false, false)
            {
                return Some(question);
            }
        }
    }
    None
}

fn path_write_question_in(
    path: &Path,
    homes: &[PathBuf],
    programs: &[PathBuf],
    variable: impl Fn(&str) -> Option<OsString>,
) -> Option<PathWriteQuestion> {
    // 1. By name, without looking at the disk: hidden home entries and `~/snap`.
    for home in homes {
        if let Ok(rest) = path.strip_prefix(home) {
            if let Some(Component::Normal(first)) = rest.components().next() {
                if first.as_encoded_bytes().starts_with(b".") || first == OsStr::new("snap") {
                    return Some(PathWriteQuestion { link: None });
                }
            }
        }
    }

    // 2. Places this computer's setup names, as named and as resolved.
    for (var, _) in MOVABLE_HOMES {
        if let Some(value) = variable(var).filter(|value| !value.is_empty()) {
            if overlaps_named_or_resolved(path, Path::new(&value), homes) {
                return Some(PathWriteQuestion { link: None });
            }
        }
    }
    for var in crate::workspace::CERTIFICATE_VARIABLES {
        if let Some(value) = variable(var).filter(|value| !value.is_empty()) {
            if overlaps_named_or_resolved(path, Path::new(&value), homes) {
                return Some(PathWriteQuestion { link: None });
            }
        }
    }
    for program in programs {
        if overlaps_named_or_resolved(path, program, homes) {
            return Some(PathWriteQuestion { link: None });
        }
    }

    // 3. Links in settings and agent-input locations. Links directly inside
    // `~/.local/bin`, `~/bin` and `<data>/applications` are skipped so
    // projects that expose a command or menu entry there do not ask.
    let xdg_dir = |var: &str, home: &Path, fallback: &str| {
        variable(var)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .filter(|value| value.is_absolute())
            .unwrap_or_else(|| home.join(fallback))
    };
    for home in homes {
        let config = xdg_dir("XDG_CONFIG_HOME", home, ".config");
        let data = xdg_dir("XDG_DATA_HOME", home, ".local/share");
        let config_systemd = config.join("systemd/user");
        let data_systemd = data.join("systemd/user");
        let dbus_services = data.join("dbus-1/services");

        for direct in [
            home.join("bin"),
            home.join("snap"),
            home.join(".local/bin"),
            home.join(".local/share"),
            home.join(".local/state"),
            config_systemd.clone(),
            data_systemd.clone(),
            dbus_services.clone(),
        ] {
            if let Some(question) = check_settings_link(&direct, path, homes) {
                return Some(question);
            }
        }

        for agent_input in crate::workspace::readable_agent_home_paths(home) {
            if let Some(question) = check_settings_link(&agent_input, path, homes) {
                return Some(question);
            }
        }

        if let Some(question) = check_directory_entry_links(home, path, homes, true, false) {
            return Some(question);
        }

        let can_scan_dir = |dir: &Path| {
            !is_too_broad(dir, homes)
                && fs::canonicalize(dir).is_ok_and(|real| !is_too_broad(&real, homes))
        };
        if can_scan_dir(&config) {
            if let Some(question) = check_directory_entry_links(&config, path, homes, false, true) {
                return Some(question);
            }
        }

        for dir in [&data, &config_systemd, &data_systemd, &dbus_services] {
            if can_scan_dir(dir) {
                if let Some(question) = check_directory_entry_links(dir, path, homes, false, false)
                {
                    return Some(question);
                }
            }
        }
    }

    None
}

/// Resolve what the person typed into the entry it would add: `~/…` and
/// paths relative to `$HOME` are taken there, links are followed to what
/// they name, and the result must be an existing folder or regular file
/// that [`refuse_chat_path_grant`] accepts for `access`.
pub fn resolve_chat_path_grant(
    raw: impl AsRef<OsStr>,
    access: PathAccess,
    canonical_root: &Path,
    common_git_directory: &Path,
) -> Result<(PathBuf, PathKind)> {
    let typed = raw.as_ref();
    ensure!(
        typed.len() <= MAX_CHAT_PATH_GRANT_BYTES,
        "That path is too long."
    );
    let expanded = expand_home_relative_path(typed, "A file or folder")?;
    let path = fs::canonicalize(&expanded)
        .with_context(|| format!("{} cannot be found", expanded.display()))?;
    let kind =
        match fs::metadata(&path).with_context(|| format!("{} cannot be read", path.display()))? {
            metadata if metadata.is_dir() => PathKind::Directory,
            metadata if metadata.is_file() => PathKind::File,
            _ => bail!(
                "{} is neither a folder nor a regular file, so it cannot be shared with a chat.",
                path.display()
            ),
        };
    validate_stored_grant_path(&path)?;
    refuse_chat_path_grant(&path, access, canonical_root, common_git_directory)?;
    Ok((path, kind))
}

/// Why a person-named file or folder could not be opened link-free for a chat
/// sandbox. Callers turn these into plain sentences for their own surface.
#[derive(Debug)]
pub(crate) enum PersonNamedOpenRefusal {
    Missing,
    Link,
    Kind,
    Other(io::Error),
}

/// Open `path` through no symbolic link anywhere on the way, requiring the
/// opened object to have kind `kind`.
pub(crate) fn open_person_named_path(
    path: &Path,
    kind: PathKind,
) -> std::result::Result<fs::File, PersonNamedOpenRefusal> {
    // Entering `.` for a folder makes the kernel traverse into it: anything
    // other than a directory fails with `ENOTDIR`, and an automounted folder
    // is mounted first. A bare `O_PATH` open would hand back the empty trigger
    // folder, and the sandbox's identity check would then refuse the start.
    let target = match kind {
        PathKind::Directory => Cow::Owned(path.join(".")),
        PathKind::File => Cow::Borrowed(path),
    };
    let descriptor = match seeddesk_core::mount_assembly::open_without_links(&target) {
        Ok(descriptor) => descriptor,
        Err(error) => {
            return Err(match error.raw_os_error() {
                Some(libc::ENOENT) => PersonNamedOpenRefusal::Missing,
                Some(libc::ELOOP) => PersonNamedOpenRefusal::Link,
                Some(libc::ENOTDIR) => PersonNamedOpenRefusal::Kind,
                _ => PersonNamedOpenRefusal::Other(error),
            });
        }
    };
    let opened = fs::File::from(descriptor);
    let metadata = opened.metadata().map_err(PersonNamedOpenRefusal::Other)?;
    let matches_kind = match kind {
        PathKind::Directory => metadata.is_dir(),
        PathKind::File => metadata.is_file(),
    };
    if !matches_kind {
        return Err(PersonNamedOpenRefusal::Kind);
    }
    Ok(opened)
}

/// Open one stored entry for a chat's sandbox through no link anywhere on the
/// way, checking that it still has the kind it was added with and is allowed
/// for `access`. Anything else is refused, and the agent starts without it.
pub fn open_chat_path_grant(
    path: &Path,
    kind: PathKind,
    access: PathAccess,
    canonical_root: &Path,
    common_git_directory: &Path,
) -> Result<fs::File> {
    validate_stored_grant_path(path)?;
    refuse_chat_path_grant(path, access, canonical_root, common_git_directory)?;
    open_person_named_path(path, kind).map_err(|refusal| match refusal {
        PersonNamedOpenRefusal::Missing => {
            anyhow::anyhow!("{} cannot be opened: not found", path.display())
        }
        PersonNamedOpenRefusal::Link => anyhow::anyhow!(
            "{} now leads elsewhere through a link, so it is not shared.",
            path.display()
        ),
        PersonNamedOpenRefusal::Kind => anyhow::anyhow!(
            "{} is no longer the {} it was when it was added.",
            path.display(),
            match kind {
                PathKind::Directory => "folder",
                PathKind::File => "file",
            }
        ),
        PersonNamedOpenRefusal::Other(error) => {
            anyhow::Error::new(error).context(format!("{} cannot be opened", path.display()))
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_home_directory;

    const CHAT: &str = "11111111111111111111111111111111";
    const CHILD: &str = "22222222222222222222222222222222";
    const GRANDCHILD: &str = "33333333333333333333333333333333";

    fn grant(path: &str, kind: PathKind, access: PathAccess) -> PathGrant {
        PathGrant {
            path: PathBuf::from(path),
            kind,
            access,
            granted_by: PathGrantSetter::Person,
        }
    }

    fn from_parent(path: &str, access: PathAccess, parent: &str) -> PathGrant {
        PathGrant {
            granted_by: PathGrantSetter::Parent {
                chat: parent.to_owned(),
            },
            ..grant(path, PathKind::Directory, access)
        }
    }

    #[test]
    fn entries_are_per_chat_durable_replaced_by_path_and_removed() {
        let (_temporary, store) = crate::tests_prelude::test_chat_store();
        assert_eq!(
            store.read_path_access(CHAT).unwrap(),
            ChatPathAccess::default()
        );
        let notes = grant("/data/notes", PathKind::Directory, PathAccess::Read);
        let list = grant("/data/list.txt", PathKind::File, PathAccess::ReadWrite);
        store
            .change_path_access(CHAT, &PathAccessChange::Add(notes.clone()))
            .unwrap();
        store
            .change_path_access(CHAT, &PathAccessChange::Add(list.clone()))
            .unwrap();
        let reopened = crate::tests_prelude::independently_reopened_chat_store(&store);
        assert_eq!(
            reopened.read_path_access(CHAT).unwrap().grants,
            vec![notes.clone(), list.clone()]
        );
        assert_eq!(
            store.read_path_access(CHILD).unwrap(),
            ChatPathAccess::default()
        );
        let writable = grant("/data/notes", PathKind::Directory, PathAccess::ReadWrite);
        let changed = store
            .change_path_access(CHAT, &PathAccessChange::Add(writable.clone()))
            .unwrap();
        assert_eq!(changed.grants, vec![writable, list.clone()]);
        let changed = store
            .change_path_access(
                CHAT,
                &PathAccessChange::SetAccess {
                    path: PathBuf::from("/data/notes"),
                    access: PathAccess::Read,
                },
            )
            .unwrap();
        assert_eq!(changed.grants[0].access, PathAccess::Read);
        assert!(store
            .change_path_access(
                CHAT,
                &PathAccessChange::SetAccess {
                    path: PathBuf::from("/data/gone"),
                    access: PathAccess::Read,
                },
            )
            .is_err());
        store
            .change_path_access(
                CHAT,
                &PathAccessChange::Remove {
                    path: PathBuf::from("/data/notes"),
                },
            )
            .unwrap();
        store
            .change_path_access(
                CHAT,
                &PathAccessChange::Remove {
                    path: PathBuf::from("/data/list.txt"),
                },
            )
            .unwrap();
        assert!(!store.path_access_path(CHAT).exists());
    }

    #[test]
    fn a_list_no_mutator_writes_is_refused() {
        let (_temporary, store) = crate::tests_prelude::test_chat_store();
        for path in [
            "relative",
            "/data/../etc",
            "/data/./x",
            "/data//x",
            "/data/",
            "/",
            "/bad\nname",
        ] {
            let access = ChatPathAccess {
                grants: vec![grant(path, PathKind::Directory, PathAccess::Read)],
            };
            assert!(
                store.write_path_access(CHAT, &access).is_err(),
                "{path:?} is refused"
            );
        }
        let twice = ChatPathAccess {
            grants: vec![
                grant("/data", PathKind::Directory, PathAccess::Read),
                grant("/data", PathKind::Directory, PathAccess::ReadWrite),
            ],
        };
        assert!(store.write_path_access(CHAT, &twice).is_err());
        let many = ChatPathAccess {
            grants: (0..=MAX_CHAT_PATH_GRANTS)
                .map(|n| grant(&format!("/data/{n}"), PathKind::File, PathAccess::Read))
                .collect(),
        };
        assert!(store.write_path_access(CHAT, &many).is_err());
        let full = ChatPathAccess {
            grants: many.grants[..MAX_CHAT_PATH_GRANTS].to_vec(),
        };
        store.write_path_access(CHAT, &full).unwrap();
        assert!(store
            .change_path_access(
                CHAT,
                &PathAccessChange::Add(grant("/more", PathKind::File, PathAccess::Read))
            )
            .is_err());
    }

    #[test]
    fn what_a_coordinator_gave_is_bounded_by_what_it_has_now() {
        let (_temporary, store) = crate::tests_prelude::test_chat_store();
        store
            .write_path_access(
                CHAT,
                &ChatPathAccess {
                    grants: vec![
                        grant("/data", PathKind::Directory, PathAccess::ReadWrite),
                        grant("/docs", PathKind::Directory, PathAccess::Read),
                    ],
                },
            )
            .unwrap();
        store
            .write_path_access(
                CHILD,
                &ChatPathAccess {
                    grants: vec![
                        from_parent("/data/project", PathAccess::ReadWrite, CHAT),
                        from_parent("/docs/manual", PathAccess::ReadWrite, CHAT),
                        from_parent("/elsewhere", PathAccess::Read, CHAT),
                    ],
                },
            )
            .unwrap();
        store
            .write_path_access(
                GRANDCHILD,
                &ChatPathAccess {
                    grants: vec![from_parent(
                        "/data/project/src",
                        PathAccess::ReadWrite,
                        CHILD,
                    )],
                },
            )
            .unwrap();
        let access = |identity| {
            store
                .effective_path_access(identity)
                .unwrap()
                .into_iter()
                .map(|grant| (grant.path, grant.access))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            access(CHILD),
            vec![
                (PathBuf::from("/data/project"), Some(PathAccess::ReadWrite)),
                (PathBuf::from("/docs/manual"), Some(PathAccess::Read)),
                (PathBuf::from("/elsewhere"), None),
            ]
        );
        assert_eq!(
            access(GRANDCHILD),
            vec![(
                PathBuf::from("/data/project/src"),
                Some(PathAccess::ReadWrite)
            )]
        );
        store
            .change_path_access(
                CHAT,
                &PathAccessChange::SetAccess {
                    path: PathBuf::from("/data"),
                    access: PathAccess::Read,
                },
            )
            .unwrap();
        assert_eq!(
            access(GRANDCHILD),
            vec![(PathBuf::from("/data/project/src"), Some(PathAccess::Read))]
        );
        store
            .change_path_access(
                CHAT,
                &PathAccessChange::Remove {
                    path: PathBuf::from("/data"),
                },
            )
            .unwrap();
        assert_eq!(access(CHILD)[0].1, None);
        assert_eq!(access(GRANDCHILD)[0].1, None);
        // An entry the person sets on the child is the person's own.
        store
            .change_path_access(
                CHILD,
                &PathAccessChange::SetAccess {
                    path: PathBuf::from("/data/project"),
                    access: PathAccess::Read,
                },
            )
            .unwrap();
        assert_eq!(access(CHILD)[0].1, Some(PathAccess::Read));
        // A chat naming itself as the giver, as no Mutator writes, gets
        // nothing from it.
        store
            .write_path_access(
                GRANDCHILD,
                &ChatPathAccess {
                    grants: vec![from_parent("/x", PathAccess::Read, GRANDCHILD)],
                },
            )
            .unwrap();
        assert_eq!(access(GRANDCHILD)[0].1, None);
    }

    #[test]
    fn nested_entries_follow_the_innermost_rule_and_lower_enclosing_folders() {
        let (_temporary, store) = crate::tests_prelude::test_chat_store();
        let access = |identity| {
            store
                .effective_path_access(identity)
                .unwrap()
                .into_iter()
                .map(|grant| (grant.path, grant.access))
                .collect::<Vec<_>>()
        };
        let from_parent = |path: &str, access, parent: &str| PathGrant {
            path: PathBuf::from(path),
            kind: PathKind::Directory,
            access,
            granted_by: PathGrantSetter::Parent {
                chat: parent.to_owned(),
            },
        };
        for read_only_first in [false, true] {
            let parent_grants = if read_only_first {
                vec![
                    grant("/data/ref", PathKind::Directory, PathAccess::Read),
                    grant("/data", PathKind::Directory, PathAccess::ReadWrite),
                    grant("/files/lock.txt", PathKind::File, PathAccess::Read),
                    grant("/files", PathKind::Directory, PathAccess::ReadWrite),
                    grant("/docs/draft", PathKind::Directory, PathAccess::ReadWrite),
                    grant("/docs", PathKind::Directory, PathAccess::Read),
                ]
            } else {
                vec![
                    grant("/data", PathKind::Directory, PathAccess::ReadWrite),
                    grant("/data/ref", PathKind::Directory, PathAccess::Read),
                    grant("/files", PathKind::Directory, PathAccess::ReadWrite),
                    grant("/files/lock.txt", PathKind::File, PathAccess::Read),
                    grant("/docs", PathKind::Directory, PathAccess::Read),
                    grant("/docs/draft", PathKind::Directory, PathAccess::ReadWrite),
                ]
            };
            store
                .write_path_access(
                    CHAT,
                    &ChatPathAccess {
                        grants: parent_grants,
                    },
                )
                .unwrap();
            store
                .write_path_access(
                    CHILD,
                    &ChatPathAccess {
                        grants: vec![
                            from_parent("/data", PathAccess::ReadWrite, CHAT),
                            from_parent("/data/ref", PathAccess::ReadWrite, CHAT),
                            from_parent("/data/chapters", PathAccess::ReadWrite, CHAT),
                            from_parent("/files", PathAccess::ReadWrite, CHAT),
                            from_parent("/docs", PathAccess::Read, CHAT),
                            from_parent("/docs/draft", PathAccess::ReadWrite, CHAT),
                        ],
                    },
                )
                .unwrap();
            store
                .write_path_access(
                    GRANDCHILD,
                    &ChatPathAccess {
                        grants: vec![
                            from_parent("/data", PathAccess::ReadWrite, CHILD),
                            from_parent("/data/chapters", PathAccess::ReadWrite, CHILD),
                        ],
                    },
                )
                .unwrap();

            assert_eq!(
                access(CHILD),
                vec![
                    (PathBuf::from("/data"), Some(PathAccess::Read)),
                    (PathBuf::from("/data/ref"), Some(PathAccess::Read)),
                    (PathBuf::from("/data/chapters"), Some(PathAccess::ReadWrite)),
                    (PathBuf::from("/files"), Some(PathAccess::Read)),
                    (PathBuf::from("/docs"), Some(PathAccess::Read)),
                    (PathBuf::from("/docs/draft"), Some(PathAccess::ReadWrite)),
                ],
                "read_only_first={read_only_first}"
            );
            assert_eq!(
                access(GRANDCHILD),
                vec![
                    (PathBuf::from("/data"), Some(PathAccess::Read)),
                    (PathBuf::from("/data/chapters"), Some(PathAccess::ReadWrite)),
                ],
                "read_only_first={read_only_first}"
            );

            store
                .change_path_access(
                    CHAT,
                    &PathAccessChange::Remove {
                        path: PathBuf::from("/data/ref"),
                    },
                )
                .unwrap();
            assert_eq!(
                &access(CHILD)[..3],
                &[
                    (PathBuf::from("/data"), Some(PathAccess::ReadWrite)),
                    (PathBuf::from("/data/ref"), Some(PathAccess::ReadWrite)),
                    (PathBuf::from("/data/chapters"), Some(PathAccess::ReadWrite)),
                ],
                "read_only_first={read_only_first}"
            );

            store
                .change_path_access(
                    CHAT,
                    &PathAccessChange::Add(grant(
                        "/data/ref",
                        PathKind::Directory,
                        PathAccess::Read,
                    )),
                )
                .unwrap();
            assert_eq!(
                &access(CHILD)[..3],
                &[
                    (PathBuf::from("/data"), Some(PathAccess::Read)),
                    (PathBuf::from("/data/ref"), Some(PathAccess::Read)),
                    (PathBuf::from("/data/chapters"), Some(PathAccess::ReadWrite)),
                ],
                "read_only_first={read_only_first}"
            );
        }
    }

    fn sealed_places() -> (tempfile::TempDir, PathBuf, PathBuf, tempfile::TempDir) {
        let (repository, root) = crate::tests_prelude::test_repository();
        let settings = crate::MutatorSettingsStore::open(&root).unwrap();
        let (canonical, common) = (settings.canonical_root, settings.common_git_directory);
        let home = agent_home_directory().unwrap();
        fs::create_dir_all(&home).unwrap();
        let data = tempfile::tempdir_in(&home).unwrap();
        (repository, canonical, common, data)
    }

    #[test]
    fn typed_paths_resolve_to_existing_folders_and_files_outside_protected_places() {
        seeddesk_test_seal::seal_test!();
        let (_repository, canonical, common, data) = sealed_places();
        let home = agent_home_directory().unwrap();
        let root = fs::canonicalize(data.path()).unwrap();
        let folder = root.join("folder");
        let file = root.join("notes.txt");
        fs::create_dir(&folder).unwrap();
        seeddesk_atomic_file::write(&file, b"notes").unwrap();
        let link = root.join("link");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        let resolve = |raw: &Path, access| {
            resolve_chat_path_grant(raw.as_os_str(), access, &canonical, &common)
        };
        assert_eq!(
            resolve(&folder, PathAccess::ReadWrite).unwrap(),
            (folder.clone(), PathKind::Directory)
        );
        assert_eq!(
            resolve(&file, PathAccess::Read).unwrap(),
            (file.clone(), PathKind::File)
        );
        let typed = format!(
            "~/{}",
            file.strip_prefix(fs::canonicalize(&home).unwrap())
                .unwrap()
                .display()
        );
        assert_eq!(
            resolve(Path::new(&typed), PathAccess::Read).unwrap().0,
            file
        );
        assert_eq!(resolve(&link, PathAccess::Read).unwrap().0, file);
        assert!(resolve(&root.join("missing"), PathAccess::Read).is_err());
        for refused in [
            Path::new("/"),
            Path::new("/tmp"),
            Path::new("/proc/self"),
            Path::new("/run"),
            Path::new("/dev/null"),
        ] {
            assert!(
                resolve(refused, PathAccess::Read).is_err(),
                "{refused:?} is refused"
            );
        }
        assert!(resolve(&home, PathAccess::Read).is_err());
        assert!(resolve(&canonical, PathAccess::Read).is_err());
        for (name, readable) in [
            (".ssh", true),
            (".claude", false),
            (".bashrc", true),
            (".cargo", true),
            (".rustup", true),
            (".cache", true),
        ] {
            let path = home.join(name);
            assert!(
                refuse_chat_path_grant(&path, PathAccess::ReadWrite, &canonical, &common).is_err(),
                "{name} is never writable"
            );
            assert_eq!(
                refuse_chat_path_grant(&path, PathAccess::Read, &canonical, &common).is_ok(),
                readable,
                "{name} readable"
            );
        }
        // Every place a chat's sandbox reads by name below `$HOME` must be
        // refused for Read & write.
        for relative in crate::workspace::AGENT_HOME_INPUTS.iter().copied().chain([
            ".rustup/settings.toml",
            ".rustup/toolchains",
            seeddesk_core::sandbox::SHARED_BUILD_CACHE_RELATIVE,
            seeddesk_core::sandbox::DEPENDENCY_RECORDS_RELATIVE,
            seeddesk_core::sandbox::CRATE_STANDING_RELATIVE,
            seeddesk_core::sandbox::DEPENDENCY_APPROVALS_RELATIVE,
        ]) {
            let path = home.join(relative);
            assert!(
                refuse_chat_path_grant(&path, PathAccess::ReadWrite, &canonical, &common).is_err(),
                "{relative}: every chat reads this; add it to NEVER_WRITABLE_IN_HOME"
            );
        }
        // A folder holding a protected one is refused like it.
        assert!(refuse_chat_path_grant(
            &home.join(".config"),
            PathAccess::ReadWrite,
            &canonical,
            &common
        )
        .is_err());
        assert!(refuse_chat_path_grant(
            &home.join("Documents"),
            PathAccess::ReadWrite,
            &canonical,
            &common
        )
        .is_ok());
    }

    #[test]
    fn never_writable_place_covers_rust_seeddesk_family_sdscheduler_and_movable_homes() {
        let homes = vec![PathBuf::from("/home/person")];
        let no_env = |_: &str| None;
        for relative in [
            ".cargo/config.toml",
            ".cache",
            ".cache/seeddesk/crate-standing",
            ".local/state/seeddesk-task-manager",
            ".config/seeddesk-mimeapps.list",
            ".config/sdscheduler",
            ".local/state/sdscheduler",
        ] {
            let path = homes[0].join(relative);
            assert!(
                never_writable_place(&path, &homes, no_env).is_some(),
                "expected {relative} to be refused"
            );
        }

        let cargo_env = |name: &str| (name == "CARGO_HOME").then(|| OsString::from("/data/cargo"));
        for path in ["/data/cargo/bin", "/data"] {
            assert!(
                never_writable_place(Path::new(path), &homes, cargo_env).is_some(),
                "expected {path} to be refused under relocated CARGO_HOME"
            );
        }

        let xdg_config_env =
            |name: &str| (name == "XDG_CONFIG_HOME").then(|| OsString::from("/data/config"));
        for name in [
            "autostart",
            "systemd",
            "environment.d",
            "git",
            "seeddesk",
            "sdscheduler",
        ] {
            let path = Path::new("/data/config").join(name);
            assert!(
                never_writable_place(&path, &homes, xdg_config_env).is_some(),
                "expected {} to be refused under XDG_CONFIG_HOME",
                path.display()
            );
        }

        let xdg_state_env =
            |name: &str| (name == "XDG_STATE_HOME").then(|| OsString::from("/data/state"));
        for path in ["/data/state/seeddesk-paint", "/data/state/sdscheduler"] {
            assert!(
                never_writable_place(Path::new(path), &homes, xdg_state_env).is_some(),
                "expected {path} to be refused under XDG_STATE_HOME"
            );
        }

        for relative in [".cache/pip", ".config/kitty", "projects/seeddesk-notes"] {
            let path = homes[0].join(relative);
            assert_eq!(
                never_writable_place(&path, &homes, no_env),
                None,
                "expected {relative} not to be refused"
            );
        }
        let root_cargo = |name: &str| (name == "CARGO_HOME").then(|| OsString::from("/"));
        assert_eq!(
            never_writable_place(Path::new("/data"), &homes, root_cargo),
            None,
            "CARGO_HOME=/ must not refuse unrelated folders"
        );
    }

    #[test]
    fn path_write_question_asks_for_hidden_setup_named_and_linked_places_only() {
        let temporary = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temporary.path()).unwrap();
        let home = root.join("home");
        let outside = root.join("outside");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let homes = vec![home.clone()];
        let no_env = |_: &str| None;

        // 1. By name without a link.
        for relative in [
            ".foo",
            ".local/share/applications",
            ".bash_aliases",
            "snap/app",
        ] {
            assert_eq!(
                path_write_question_in(&home.join(relative), &homes, &[], no_env),
                Some(PathWriteQuestion { link: None }),
                "expected {relative} to ask without a link"
            );
        }
        let xdg_config =
            |name: &str| (name == "XDG_CONFIG_HOME").then(|| OsString::from("/data/config"));
        for path in ["/data/config/kitty", "/data"] {
            assert_eq!(
                path_write_question_in(Path::new(path), &homes, &[], xdg_config),
                Some(PathWriteQuestion { link: None }),
                "expected {path} to ask under XDG_CONFIG_HOME"
            );
        }

        // 2. Links in home, two-level config, systemd units, and agent skills.
        let bashrc_target = home.join("dotfiles/bash/bashrc");
        fs::create_dir_all(bashrc_target.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(&bashrc_target, b"# bash\n").unwrap();
        let bashrc_link = home.join(".bashrc");
        std::os::unix::fs::symlink(Path::new("dotfiles/bash/bashrc"), &bashrc_link).unwrap();

        let fish_target = home.join("dots/fish/config.fish");
        fs::create_dir_all(fish_target.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(&fish_target, b"# fish\n").unwrap();
        let fish_dir = home.join(".config/fish");
        fs::create_dir_all(&fish_dir).unwrap();
        let fish_link = fish_dir.join("config.fish");
        std::os::unix::fs::symlink(&fish_target, &fish_link).unwrap();

        let units_target = home.join("dots/units");
        fs::create_dir_all(&units_target).unwrap();
        fs::create_dir_all(home.join(".config/systemd")).unwrap();
        let units_link = home.join(".config/systemd/user");
        std::os::unix::fs::symlink(&units_target, &units_link).unwrap();

        let skills_target = home.join("skills");
        fs::create_dir_all(&skills_target).unwrap();
        fs::create_dir_all(home.join(".claude")).unwrap();
        let skills_link = home.join(".claude/skills");
        std::os::unix::fs::symlink(&skills_target, &skills_link).unwrap();

        assert_eq!(
            path_write_question_in(&home.join("dotfiles"), &homes, &[], no_env),
            Some(PathWriteQuestion {
                link: Some(bashrc_link.clone())
            })
        );
        assert_eq!(
            path_write_question_in(&bashrc_target, &homes, &[], no_env),
            Some(PathWriteQuestion {
                link: Some(bashrc_link)
            })
        );
        assert_eq!(
            path_write_question_in(&fish_target, &homes, &[], no_env),
            Some(PathWriteQuestion {
                link: Some(fish_link)
            })
        );
        assert_eq!(
            path_write_question_in(&units_target, &homes, &[], no_env),
            Some(PathWriteQuestion {
                link: Some(units_link)
            })
        );
        assert_eq!(
            path_write_question_in(&skills_target, &homes, &[], no_env),
            Some(PathWriteQuestion {
                link: Some(skills_link)
            })
        );

        // 3. Setup-named places outside the home (through a link, certs, agent programs).
        let disk = outside.join("disk");
        let disk_cargo_bin = disk.join("cargo/bin");
        fs::create_dir_all(&disk_cargo_bin).unwrap();
        let data_link = outside.join("data");
        std::os::unix::fs::symlink(&disk, &data_link).unwrap();
        let linked_cargo_home = data_link.join("cargo");
        let linked_cargo_env = |name: &str| {
            (name == "CARGO_HOME").then(|| linked_cargo_home.as_os_str().to_os_string())
        };
        for candidate in [&disk_cargo_bin, &disk] {
            assert_eq!(
                never_writable_place(candidate, &homes, linked_cargo_env),
                None,
                "linked CARGO_HOME target {} is caught by the question, not never_writable_place",
                candidate.display()
            );
            assert_eq!(
                path_write_question_in(candidate, &homes, &[], linked_cargo_env),
                Some(PathWriteQuestion { link: None }),
                "expected {} to ask via resolved CARGO_HOME",
                candidate.display()
            );
        }

        let certs_dir = outside.join("certs");
        let cert_file = certs_dir.join("ca.pem");
        fs::create_dir_all(&certs_dir).unwrap();
        seeddesk_atomic_file::write(&cert_file, b"cert\n").unwrap();
        let cert_env =
            |name: &str| (name == "SSL_CERT_FILE").then(|| cert_file.as_os_str().to_os_string());
        assert_eq!(
            path_write_question_in(&certs_dir, &homes, &[], cert_env),
            Some(PathWriteQuestion { link: None })
        );

        let tools_dir = outside.join("tools");
        let claude_bin = tools_dir.join("bin/claude");
        fs::create_dir_all(claude_bin.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(&claude_bin, b"#!/bin/sh\n").unwrap();
        assert_eq!(
            path_write_question_in(&tools_dir, &homes, &[claude_bin], no_env),
            Some(PathWriteQuestion { link: None })
        );

        // 4. Ordinary folders ask nothing, including projects linked from
        //    `~/.local/bin` or `~/.local/share/applications`, a link to home,
        //    and a dangling link.
        let documents = home.join("Documents");
        let project = home.join("project");
        let project_tool = project.join("target/tool");
        let project_desktop = project.join("tool.desktop");
        fs::create_dir_all(&documents).unwrap();
        fs::create_dir_all(project_tool.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(&project_tool, b"#!/bin/sh\n").unwrap();
        seeddesk_atomic_file::write(&project_desktop, b"[Desktop Entry]\n").unwrap();
        fs::create_dir_all(home.join(".local/bin")).unwrap();
        fs::create_dir_all(home.join(".local/share/applications")).unwrap();
        std::os::unix::fs::symlink(&project_tool, home.join(".local/bin/tool")).unwrap();
        std::os::unix::fs::symlink(
            &project_desktop,
            home.join(".local/share/applications/tool.desktop"),
        )
        .unwrap();

        assert_eq!(
            path_write_question_in(&documents, &homes, &[], no_env),
            None
        );
        assert_eq!(path_write_question_in(&project, &homes, &[], no_env), None);

        std::os::unix::fs::symlink(&home, home.join(".home")).unwrap();
        std::os::unix::fs::symlink(home.join("does-not-exist"), home.join(".gone")).unwrap();
        assert_eq!(
            path_write_question_in(&documents, &homes, &[], no_env),
            None
        );
    }

    #[test]
    fn shared_refusal_list_covers_quarantine_store_provider_state_and_runtime_exemptions() {
        seeddesk_test_seal::seal_test!();
        let home = agent_home_directory().unwrap();
        fs::create_dir_all(&home).unwrap();
        let (_repository, root) =
            crate::tests_prelude::test_repository_in(tempfile::TempDir::new_in(&home).unwrap());
        let settings = crate::MutatorSettingsStore::open(&root).unwrap();
        let (canonical, common) = (
            settings.canonical_root.clone(),
            settings.common_git_directory.clone(),
        );
        let parent = canonical.parent().unwrap().to_path_buf();

        let assert_accepted = |path: &Path, allow_read_write: bool| {
            crate::validate_agent_read_only_mount(path.as_os_str(), &canonical, &common)
                .unwrap_or_else(|error| {
                    panic!(
                        "expected Read-only directory {} to pass: {error:#}",
                        path.display()
                    )
                });
            resolve_chat_path_grant(path.as_os_str(), PathAccess::Read, &canonical, &common)
                .unwrap_or_else(|error| {
                    panic!("expected Read grant {} to pass: {error:#}", path.display())
                });
            if allow_read_write {
                resolve_chat_path_grant(
                    path.as_os_str(),
                    PathAccess::ReadWrite,
                    &canonical,
                    &common,
                )
                .unwrap_or_else(|error| {
                    panic!(
                        "expected ReadWrite grant {} to pass: {error:#}",
                        path.display()
                    )
                });
            }
        };
        let assert_refused = |path: &Path, expected_fragment: &str| {
            let mount_err =
                crate::validate_agent_read_only_mount(path.as_os_str(), &canonical, &common)
                    .unwrap_err();
            let mount_text = format!("{mount_err:#}");
            assert!(
                mount_text.contains(expected_fragment),
                "Read-only directory {} refusal {mount_text:?} did not mention {expected_fragment:?}",
                path.display()
            );
            for access in [PathAccess::Read, PathAccess::ReadWrite] {
                let grant_err =
                    resolve_chat_path_grant(path.as_os_str(), access, &canonical, &common)
                        .unwrap_err();
                let grant_text = format!("{grant_err:#}");
                assert!(
                    grant_text.contains(expected_fragment),
                    "{access:?} grant {} refusal {grant_text:?} did not mention {expected_fragment:?}",
                    path.display()
                );
            }
        };

        let sibling = parent.join("sibling");
        fs::create_dir(&sibling).unwrap();
        assert_accepted(&sibling, true);
        assert!(!parent
            .join(crate::store::QUARANTINE_STORAGE_ROOT_NAME)
            .exists());

        let quarantine_checkout = crate::store::quarantine_storage_directory(&canonical).unwrap();
        let quarantine_root = quarantine_checkout.parent().unwrap().to_path_buf();
        let cell_x = quarantine_checkout.join("cells/x");
        fs::create_dir_all(&cell_x).unwrap();
        for forbidden in [&quarantine_root, &quarantine_checkout, &cell_x] {
            assert_refused(forbidden, "Quarantine");
        }
        for access in [PathAccess::Read, PathAccess::ReadWrite] {
            let err =
                open_chat_path_grant(&cell_x, PathKind::Directory, access, &canonical, &common)
                    .unwrap_err();
            assert!(format!("{err:#}").contains("Quarantine"), "{err:#}");
        }
        assert_accepted(&sibling, true);

        let ext_clone = home.join(".local/share/seeddesk/app-repositories/ext");
        fs::create_dir_all(&ext_clone).unwrap();
        assert_refused(&ext_clone, "app repositories' store");
        assert_refused(&home.join(".local"), "app repositories' store");
        let fonts = home.join(".local/share/fonts");
        fs::create_dir_all(&fonts).unwrap();
        assert_accepted(&fonts, true);

        let elsewhere = home.join("elsewhere");
        let moved_codex = elsewhere.join("codex");
        let moved_agy = elsewhere.join("agy");
        fs::create_dir_all(&moved_codex).unwrap();
        fs::create_dir_all(&moved_agy).unwrap();
        std::env::set_var("CODEX_HOME", &moved_codex);
        std::env::set_var("ANTIGRAVITY_APP_DATA_DIR", &moved_agy);
        assert_refused(&moved_codex, "account state");
        assert_refused(&moved_agy, "account state");
        assert_refused(&elsewhere, "account state");

        let gemini_real = home.join("gemini-real");
        fs::create_dir_all(&gemini_real).unwrap();
        std::os::unix::fs::symlink(&gemini_real, home.join(".gemini")).unwrap();
        assert_refused(&gemini_real, "account state");

        fs::create_dir_all(home.join(".config/antigravity")).unwrap();
        assert_accepted(&home.join(".config"), false);

        let outside_tmp = tempfile::tempdir().unwrap();
        assert_refused(outside_tmp.path(), "runtime folders");

        // 7. A stored disallowed or missing Settings directory produces a
        //    ReadOnlyDirectory refusal carrying the folder sentence.
        let disallowed = outside_tmp.path().display().to_string();
        settings
            .update(|file| file.read_only_mounts = vec![disallowed.clone()])
            .unwrap();
        let error = settings.opened_read_only_mounts().unwrap_err();
        let (reason, detail) =
            crate::ChatStartupRefusalReason::of(&error).expect("expected startup refusal");
        assert_eq!(reason, crate::ChatStartupRefusalReason::ReadOnlyDirectory);
        let detail = detail.expect("expected refusal detail naming folder");
        assert!(detail.contains(&disallowed), "{detail}");

        let missing = home.join("missing-read-only-mount");
        settings
            .update(|file| file.read_only_mounts = vec![missing.display().to_string()])
            .unwrap();
        let missing_error = settings.opened_read_only_mounts().unwrap_err();
        let (missing_reason, missing_detail) = crate::ChatStartupRefusalReason::of(&missing_error)
            .expect("expected startup refusal for missing directory");
        assert_eq!(
            missing_reason,
            crate::ChatStartupRefusalReason::ReadOnlyDirectory
        );
        let missing_detail = missing_detail.expect("expected refusal detail naming missing folder");
        assert!(
            missing_detail.contains(&missing.display().to_string()),
            "{missing_detail}"
        );

        let session_fs = seeddesk_core::locations::SESSION_FILESYSTEMS_DIRECTORY;
        let allowed_mounted = [
            "/run/media/alex/STICK".to_owned(),
            "/run/media/alex/STICK/photos".to_owned(),
            format!("{session_fs}/1000/0123456789abcdef0123456789abcdef/photos"),
        ];
        for path in &allowed_mounted {
            refuse_hidden_mutator_paths(Path::new(path), &canonical, &common)
                .unwrap_or_else(|error| panic!("expected {path} to pass: {error:#}"));
        }
        let refused_runtime = [
            "/run".to_owned(),
            "/run/media".to_owned(),
            "/run/media/alex".to_owned(),
            format!("{session_fs}/1000"),
            "/run/user/1000".to_owned(),
            "/run/seeddesk/launches".to_owned(),
            "/run/mediabox/alex/STICK".to_owned(),
        ];
        for path in &refused_runtime {
            assert!(
                refuse_hidden_mutator_paths(Path::new(path), &canonical, &common).is_err(),
                "expected {path} to be refused"
            );
        }
    }

    #[test]
    fn opening_for_the_sandbox_refuses_what_changed_since_it_was_added() {
        seeddesk_test_seal::seal_test!();
        let (_repository, canonical, common, data) = sealed_places();
        let root = fs::canonicalize(data.path()).unwrap();
        let folder = root.join("folder");
        let file = root.join("plain.txt");
        fs::create_dir(&folder).unwrap();
        seeddesk_atomic_file::write(&file, b"plain").unwrap();
        let open = |path: &Path, kind| {
            open_chat_path_grant(path, kind, PathAccess::ReadWrite, &canonical, &common)
        };
        assert!(open_person_named_path(&folder, PathKind::Directory).is_ok());
        assert!(open_person_named_path(&file, PathKind::File).is_ok());
        assert!(matches!(
            open_person_named_path(&file, PathKind::Directory),
            Err(PersonNamedOpenRefusal::Kind)
        ));
        assert!(matches!(
            open_person_named_path(&folder, PathKind::File),
            Err(PersonNamedOpenRefusal::Kind)
        ));
        assert!(matches!(
            open_person_named_path(&root.join("missing"), PathKind::Directory),
            Err(PersonNamedOpenRefusal::Missing)
        ));
        assert!(open(&folder, PathKind::Directory).is_ok());
        assert!(open(&folder, PathKind::File).is_err());
        let elsewhere = root.join("elsewhere");
        fs::create_dir_all(elsewhere.join("nested")).unwrap();
        seeddesk_atomic_file::write(elsewhere.join("inside"), b"x").unwrap();
        fs::remove_dir(&folder).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &folder).unwrap();
        assert!(matches!(
            open_person_named_path(&folder, PathKind::Directory),
            Err(PersonNamedOpenRefusal::Link)
        ));
        assert!(matches!(
            open_person_named_path(&folder.join("nested"), PathKind::Directory),
            Err(PersonNamedOpenRefusal::Link)
        ));
        assert!(matches!(
            open_person_named_path(&folder.join("inside"), PathKind::File),
            Err(PersonNamedOpenRefusal::Link)
        ));
        assert!(open(&folder, PathKind::Directory).is_err());
        assert!(open(&folder.join("inside"), PathKind::File).is_err());
        assert!(open(&root.join("missing"), PathKind::Directory).is_err());
    }
}
