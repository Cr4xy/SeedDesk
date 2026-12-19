//! Concluded Git operations whose private pseudo-refs survived sandbox cleanup.

use super::git::ChatGit;
use anyhow::{bail, ensure, Context, Result};
use std::{fs, io, path::Path};

/// Git fails to delete worktree pseudo-refs when common packed-refs is read-only; remove only
/// concluded leftovers, never active operations.
pub fn settle_concluded_sequencer_markers(git: &ChatGit) -> Result<Option<String>> {
    let git_dir: &Path = git.tree().private_path();
    let mut markers = Vec::new();
    let mut active = Vec::new();
    for name in [
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "AUTO_MERGE",
        "MERGE_HEAD",
        "sequencer",
        "rebase-merge",
        "rebase-apply",
        "BISECT_START",
        "index.lock",
    ] {
        let path = git_dir.join(name);
        match fs::symlink_metadata(&path) {
            Ok(metadata) => {
                if matches!(name, "CHERRY_PICK_HEAD" | "REVERT_HEAD" | "AUTO_MERGE") {
                    ensure!(metadata.file_type().is_file(),
                        "Git operation marker is not a regular file: {}. Inspect it before continuing.", path.display());
                    markers.push(path);
                } else {
                    active.push(path);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("inspect Git operation state at {}", path.display()))
            }
        }
    }
    if markers.is_empty() && active.is_empty() {
        return Ok(None);
    }
    let files = markers
        .iter()
        .chain(&active)
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let unmerged = git.stdout(
        git.tree().ls_files(&["--unmerged", "-z"]),
        "check the index for unresolved conflicts",
    )?;
    let reason = if !unmerged.is_empty() {
        Some("the index has unresolved conflicts")
    } else if !active.is_empty() {
        Some("another Git operation or lock is still present")
    } else if !git
        .stdout(
            git.tree()
                .status(&["--porcelain=v1", "--untracked-files=all"]),
            "check whether the retained Git operation has pending changes",
        )?
        .is_empty()
    {
        Some("the worktree has staged, unstaged, or untracked changes")
    } else {
        None
    };
    if let Some(reason) = reason {
        bail!("Cannot clear retained cherry-pick, revert or merge state: {reason}. Finish or abort the operation before continuing. State files: {files}");
    }
    for path in &markers {
        fs::remove_file(path)
            .with_context(|| format!("remove concluded Git operation marker {}", path.display()))?;
    }
    let names = markers
        .iter()
        .map(|path| path.file_name().unwrap().to_string_lossy())
        .collect::<Vec<_>>()
        .join(", ");
    let _ = crate::diagnostic_line(format!(
        "mutator_settled_concluded_operation_markers markers={names}\n"
    ));
    Ok(Some(format!(
        "Cleared leftover Git operation markers ({names}); the index and worktree are clean."
    )))
}
