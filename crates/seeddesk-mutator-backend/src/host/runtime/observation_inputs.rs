//! Gates `inspect_workspace_observation` (dozens of sandboxed Git forks per call) on input watches
//! so idle/parked chats stop polling Git every tick.
//! Compares ref values because the merge manager rewrites its integration ref to the same commit;
//! incomplete watches or failed/unsettled runs fall back to always observing.

use crate::workspace::{ACCOUNTED_REFERENCES, MERGE_MANAGER_REFERENCES};
use crate::{diagnostic_line, ChatWorkspace, ReferenceFiles};
use anyhow::{Context, Result};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    os::fd::{AsFd, BorrowedFd},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

/// How many directories [`WorkingTree`] follows across one chat's worktrees.
/// SeedDesk's own tree has some six hundred. Past this the chat observes on
/// every request, as before, rather than hold that many kernel watches.
const MAX_WATCHED_DIRECTORIES: usize = 8192;

pub struct ObservationInputs {
    references: Option<seeddesk_wait::Paths>,
    files: Option<seeddesk_wait::Paths>,
    /// Release outputs read by the build input stamp; changes count only while no build is running
    /// because the active build rewrites them continually.
    /// Build completion changes build state, which triggers an observation anyway.
    outputs: Option<seeddesk_wait::Paths>,
    tree: Option<Arc<WorkingTree>>,
    readers: BTreeMap<PathBuf, ReferenceFiles>,
    /// What [`reference_values`] answered when the last observation began,
    /// or `None` when it could not say.
    observed_references: Option<String>,
    observed_build_revision: Option<u64>,
    observed_epoch: Option<u64>,
    changed: bool,
}

impl ObservationInputs {
    /// Inputs nothing watches, so that every request observes: the host's
    /// state before its watches are set up, and a host that could not set
    /// them up.
    pub fn unwatched() -> Self {
        Self {
            references: None,
            files: None,
            outputs: None,
            tree: None,
            readers: BTreeMap::new(),
            observed_references: None,
            observed_build_revision: None,
            observed_epoch: None,
            changed: true,
        }
    }

    /// Watch everything an observation of `workspace` reads. A watch that
    /// cannot be set up is reported once and left out, which leaves every
    /// request observing.
    pub fn watching(workspace: &ChatWorkspace) -> Self {
        let mut inputs = Self::unwatched();
        let report = |what: &str, error: &dyn std::fmt::Display| {
            let _ = diagnostic_line(format!(
                "mutator_observation_inputs_unwatched chat={} watch={what} reason={}\n",
                workspace.identity,
                serde_json::to_string(&error.to_string()).unwrap_or_default()
            ));
        };
        match seeddesk_wait::Paths::new(reference_paths(workspace)) {
            Ok(paths) => inputs.references = Some(paths),
            Err(error) => report("references", &error),
        }
        match seeddesk_wait::Paths::new(file_paths(workspace)) {
            Ok(paths) => inputs.files = Some(paths),
            Err(error) => report("files", &error),
        }
        match seeddesk_wait::Paths::new(output_paths(workspace)) {
            Ok(paths) => inputs.outputs = Some(paths),
            Err(error) => report("outputs", &error),
        }
        match WorkingTree::new() {
            Ok(tree) => {
                tree.follow(working_tree_roots(workspace));
                inputs.tree = Some(Arc::new(tree));
            }
            Err(error) => report("working-tree", &error),
        }
        inputs
    }

    /// Follow a workspace that may have opened a worktree since the last
    /// call, and say whether that changed what is watched.
    pub fn follow(&mut self, workspace: &ChatWorkspace) -> bool {
        let mut moved = false;
        if let Some(paths) = self.references.as_mut() {
            moved |= paths
                .replace(reference_paths(workspace))
                .unwrap_or_else(|_| {
                    self.references = None;
                    true
                });
        }
        if let Some(paths) = self.files.as_mut() {
            moved |= paths.replace(file_paths(workspace)).unwrap_or_else(|_| {
                self.files = None;
                true
            });
        }
        if let Some(paths) = self.outputs.as_mut() {
            moved |= paths.replace(output_paths(workspace)).unwrap_or_else(|_| {
                self.outputs = None;
                true
            });
        }
        if let Some(tree) = &self.tree {
            moved |= tree.follow(working_tree_roots(workspace));
        }
        self.changed |= moved;
        moved
    }

    /// The descriptors the host waits on beside its others; any of them
    /// becoming readable is a call for [`Self::take`].
    pub fn descriptors(&self) -> Vec<BorrowedFd<'_>> {
        let mut descriptors = Vec::new();
        descriptors.extend(self.references.as_ref().map(AsFd::as_fd));
        descriptors.extend(self.files.as_ref().map(AsFd::as_fd));
        descriptors.extend(self.outputs.as_ref().map(AsFd::as_fd));
        descriptors.extend(self.tree.as_ref().map(|tree| tree.changes.as_fd()));
        descriptors
    }

    /// Read what the watches saw, and say whether it changed an input an
    /// observation of `workspace` reads. `building` says this chat's own
    /// build is running, whose outputs change continually.
    pub fn take(&mut self, workspace: &ChatWorkspace, building: bool) -> bool {
        let mut changed = false;
        if let Some(paths) = self.references.as_mut() {
            match paths.take() {
                Ok(true) => {
                    let values = reference_values(&mut self.readers, workspace).ok();
                    changed |= values.is_none() || values != self.observed_references;
                }
                Ok(false) => {}
                Err(_) => {
                    self.references = None;
                    changed = true;
                }
            }
        }
        if let Some(paths) = self.files.as_mut() {
            match paths.take() {
                Ok(seen) => changed |= seen,
                Err(_) => {
                    self.files = None;
                    changed = true;
                }
            }
        }
        if let Some(paths) = self.outputs.as_mut() {
            match paths.take() {
                Ok(seen) => changed |= seen && !building,
                Err(_) => {
                    self.outputs = None;
                    changed = true;
                }
            }
        }
        if let Some(tree) = &self.tree {
            changed |= tree.take();
        }
        let news = changed && !self.changed;
        self.changed |= changed;
        news
    }

    pub fn observation_due(&self, build_revision: u64, epoch: u64) -> bool {
        self.changed
            || !self.covers()
            || self.observed_build_revision != Some(build_revision)
            || self.observed_epoch != Some(epoch)
    }

    /// Note that an observation of `workspace` begins now, and answer the
    /// working-tree watch it brings up to date before reading the worktree.
    pub fn observing(
        &mut self,
        workspace: &ChatWorkspace,
        build_revision: u64,
        epoch: u64,
    ) -> Option<Arc<WorkingTree>> {
        self.changed = false;
        self.observed_build_revision = Some(build_revision);
        self.observed_epoch = Some(epoch);
        self.observed_references = reference_values(&mut self.readers, workspace).ok();
        self.tree.clone()
    }

    /// The observation that began last did not settle what it read, so the
    /// next request observes again.
    pub fn unsettled(&mut self) {
        self.changed = true;
    }

    fn covers(&self) -> bool {
        self.references.is_some()
            && self.files.is_some()
            && self.outputs.is_some()
            && self.tree.as_ref().is_some_and(|tree| tree.covers())
    }
}

/// The common Git directories an observation of `workspace` reads
/// references in: SeedDesk's, and each asset repository clone's it has a
/// worktree in.
fn common_directories(workspace: &ChatWorkspace) -> Vec<PathBuf> {
    let mut directories = vec![workspace.common_git_directory.clone()];
    directories.extend(
        workspace
            .app_worktrees
            .iter()
            .map(|app| app.clone.join(".git")),
    );
    directories
}

/// The reference files whose values [`reference_values`] reads, beside the
/// ones `readiness::workspace_paths` already follows.
fn reference_paths(workspace: &ChatWorkspace) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for common in common_directories(workspace) {
        // The canonical checkout's HEAD names canonical: a child chat's
        // accounted history, the landing check and the forecast read it.
        paths.push(common.join("HEAD"));
        if let Ok(head) = fs::read_to_string(common.join("HEAD")) {
            if let Some(target) = head.trim_end().strip_prefix("ref: ") {
                if target.starts_with("refs/") && !target.contains("..") {
                    paths.push(common.join(target));
                }
            }
        }
        paths.push(common.join(ACCOUNTED_REFERENCES.trim_end_matches('/')));
        let merge_manager = common.join(MERGE_MANAGER_REFERENCES.trim_end_matches('/'));
        if let Ok(entries) = fs::read_dir(&merge_manager) {
            paths.extend(
                entries
                    .filter_map(Result::ok)
                    .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
                    .map(|entry| entry.path())
                    .take(64),
            );
        }
        paths.push(merge_manager);
    }
    paths
}

fn file_paths(workspace: &ChatWorkspace) -> Vec<PathBuf> {
    let mut paths = vec![
        workspace.private_git_directory.join("MERGE_HEAD"),
        workspace.merge_history_pending_directory(),
    ];
    if !workspace.has_worktree() {
        if let Some(gate) = workspace.gate_checkout_path() {
            paths.push(gate.join(".git"));
            if let Some(leaf) = gate.file_name() {
                paths.push(
                    workspace
                        .common_git_directory
                        .join("worktrees")
                        .join(leaf)
                        .join("HEAD"),
                );
            }
        }
    }
    for app in &workspace.app_worktrees {
        paths.push(app.private_git_directory.join("MERGE_HEAD"));
    }
    paths
}

/// The release directory the build input stamp reads, and what it holds.
fn output_paths(workspace: &ChatWorkspace) -> Vec<PathBuf> {
    let release = workspace.path.join("target/release");
    let mut paths = Vec::new();
    if let Ok(entries) = fs::read_dir(&release) {
        paths.extend(
            entries
                .filter_map(Result::ok)
                .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
                .map(|entry| entry.path())
                .take(64),
        );
    }
    paths.push(release);
    paths
}

/// Digest of ref values read outside `readiness::workspace_paths`: each repo's canonical checkout
/// HEAD and every ref `merged_in_commits` subtracts work by.
fn reference_values(
    readers: &mut BTreeMap<PathBuf, ReferenceFiles>,
    workspace: &ChatWorkspace,
) -> Result<String> {
    let mut digest = Sha256::new();
    for common in common_directories(workspace) {
        let reader = readers
            .entry(common.clone())
            .or_insert_with(|| ReferenceFiles::new(&common, None));
        digest.update(common.as_os_str().as_encoded_bytes());
        digest.update(b"\0");
        digest.update(
            reader
                .accounting_state(Some("main-worktree/HEAD"))?
                .as_bytes(),
        );
        digest.update(b"\n");
    }
    Ok(seeddesk_core::digest::hex(digest.finalize()))
}

/// The worktrees an observation of `workspace` reads files in, with where
/// each keeps its Git state, as the chat's record names it.
fn working_tree_roots(workspace: &ChatWorkspace) -> Vec<crate::ChatGitPlaces> {
    let mut roots = Vec::new();
    if workspace.has_worktree() {
        roots.push(workspace.git_places());
    }
    roots.extend(
        workspace
            .app_worktrees
            .iter()
            .filter_map(|app| workspace.app_git_places(app).ok()),
    );
    roots
}

/// Watches every non-ignored worktree directory (the only places uncommitted files can live).
/// New directories are added on the next observation via [`Self::prepare`] before reading the
/// worktree so nothing created in between is missed.
pub struct WorkingTree {
    changes: seeddesk_wait::Changes,
    state: Mutex<TreeState>,
}

#[derive(Default)]
struct TreeState {
    roots: Vec<crate::ChatGitPlaces>,
    watched: BTreeMap<i32, PathBuf>,
    directories: BTreeSet<PathBuf>,
    /// Whether the watched set must be read again before the next
    /// observation reads the worktrees.
    rescan: bool,
    /// Whether the watched set covered every root when it was last read.
    covered: bool,
}

impl WorkingTree {
    fn new() -> io::Result<Self> {
        Ok(Self {
            changes: seeddesk_wait::Changes::new()?,
            state: Mutex::new(TreeState::default()),
        })
    }

    fn state(&self) -> MutexGuard<'_, TreeState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn follow(&self, roots: Vec<crate::ChatGitPlaces>) -> bool {
        let mut state = self.state();
        if state.roots == roots {
            return false;
        }
        state.roots = roots;
        state.rescan = true;
        state.covered = false;
        true
    }

    /// Whether the watched set is whole, or about to be read again by the
    /// observation a change already calls for.
    fn covers(&self) -> bool {
        let state = self.state();
        state.covered || state.roots.is_empty()
    }

    fn take(&self) -> bool {
        let Ok(events) = self.changes.take() else {
            let mut state = self.state();
            state.rescan = true;
            state.covered = false;
            return true;
        };
        let mut state = self.state();
        let mut changed = false;
        for event in events {
            // Kernel overflow: what changed, and where, is lost.
            if event.key < 0 {
                state.rescan = true;
                changed = true;
                continue;
            }
            // A watch this retired reports its own removal last.
            let Some(directory) = state.watched.get(&event.key).cloned() else {
                continue;
            };
            changed = true;
            if event.invalidated {
                state.rescan = true;
                continue;
            }
            if let Some(name) = event.name.filter(|_| !event.removed) {
                let path = directory.join(name);
                if !state.directories.contains(&path)
                    && fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_dir())
                {
                    state.rescan = true;
                }
            }
        }
        changed
    }

    /// Bring the watched set up to date before an observation reads the
    /// worktrees, when a change asked for that or the set is not whole. One
    /// Git process per root says which directories it ignores.
    pub fn prepare(&self) {
        let roots = {
            let mut state = self.state();
            if !state.rescan && state.covered {
                return;
            }
            // Cleared first: a directory created from here on is seen by the
            // watch on its parent and asks again.
            state.rescan = false;
            state.roots.clone()
        };
        let ignored = roots
            .iter()
            .map(ignored_directories)
            .collect::<Result<Vec<_>>>();
        // Held while watching, so every event read meanwhile finds its
        // directory's watch already known.
        let mut state = self.state();
        if state.roots != roots {
            // Followed elsewhere meanwhile; that change asks again.
            return;
        }
        let mut watched = BTreeMap::new();
        let mut directories = BTreeSet::new();
        let outcome = ignored.and_then(|ignored| {
            for (root, ignored) in roots.iter().zip(&ignored) {
                self.watch_below(&root.worktree, ignored, &mut watched, &mut directories)?;
            }
            Ok(())
        });
        match outcome {
            Ok(()) => {
                for key in state.watched.keys() {
                    if !watched.contains_key(key) {
                        let _ = self.changes.unwatch(*key);
                    }
                }
                state.watched = watched;
                state.directories = directories;
                state.covered = true;
            }
            Err(error) => {
                let retired = std::mem::take(&mut state.watched);
                for key in retired
                    .keys()
                    .chain(watched.keys())
                    .collect::<BTreeSet<_>>()
                {
                    let _ = self.changes.unwatch(*key);
                }
                state.directories.clear();
                state.covered = false;
                let _ = diagnostic_line(format!(
                    "mutator_working_tree_unwatched reason={}\n",
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
            }
        }
    }

    /// Watch each directory before listing its children so concurrent subdirectory creations are
    /// not missed.
    fn watch_below(
        &self,
        root: &Path,
        ignored: &BTreeSet<PathBuf>,
        watched: &mut BTreeMap<i32, PathBuf>,
        directories: &mut BTreeSet<PathBuf>,
    ) -> Result<()> {
        let mut pending = vec![root.to_owned()];
        while let Some(directory) = pending.pop() {
            anyhow::ensure!(
                directories.len() < MAX_WATCHED_DIRECTORIES,
                "the worktrees hold more than {MAX_WATCHED_DIRECTORIES} directories"
            );
            match self.changes.watch_key(&directory) {
                Ok(key) => {
                    watched.insert(key, directory.clone());
                }
                // Removed since its parent was listed; the parent saw that.
                Err(error) if error.kind() == io::ErrorKind::NotFound && directory != root => {
                    continue
                }
                Err(error) => {
                    return Err(error).with_context(|| format!("watch {}", directory.display()))
                }
            }
            directories.insert(directory.clone());
            let entries = match fs::read_dir(&directory) {
                Ok(entries) => entries,
                Err(error) if error.kind() == io::ErrorKind::NotFound && directory != root => {
                    continue
                }
                Err(error) => {
                    return Err(error).with_context(|| format!("list {}", directory.display()))
                }
            };
            for entry in entries {
                let entry = entry.with_context(|| format!("list {}", directory.display()))?;
                if entry.file_name() == ".git" {
                    continue;
                }
                let path = entry.path();
                if entry.file_type().is_ok_and(|kind| kind.is_dir()) && !ignored.contains(&path) {
                    pending.push(path);
                }
            }
        }
        Ok(())
    }
}

/// The directories Git ignores in the worktree `root`: only those an
/// ignore rule matches. A directory that merely holds nothing but ignored
/// files is not one, since a new file in it would be untracked work.
fn ignored_directories(places: &crate::ChatGitPlaces) -> Result<BTreeSet<PathBuf>> {
    let root = &places.worktree;
    let git = places.open()?;
    let listed = git.stdout(
        git.tree().status(&[
            "--porcelain=v1",
            "-z",
            "--ignored=matching",
            "--untracked-files=normal",
        ]),
        "list the directories Git ignores in a Mutator worktree",
    )?;
    Ok(listed
        .split('\0')
        .filter_map(|entry| entry.strip_prefix("!! "))
        .filter_map(|path| path.strip_suffix('/'))
        .map(|path| root.join(path))
        .collect())
}

#[cfg(test)]
#[path = "observation_inputs_tests.rs"]
mod tests;
