//! Git on a chat's trees, as the chat host and the Mutator window run it.
//!
//! Every command is built by `seeddesk_agent_git`, which names the Git
//! directories, reads only host-only configuration and switches off every
//! program Git could start. This module runs those commands: a command that
//! writes into a chat's places or reads through its worktree is confined
//! with Landlock to what that chat's agent can reach anyway
//! ([`ConfinedGit`]), and every other command, which opens no name an agent
//! can swap, runs in the auxiliary containment as it is.
//!
//! The rule sets live here, in one place, and each stays the chat's own:
//!
//! - every run reads and executes `/usr`, reads `/etc` and `/dev/urandom`,
//!   reads and writes `/dev/null` (the helper adds these itself), reads the
//!   common Git directory and each file its configuration includes;
//! - a read through a worktree also reads the worktree;
//! - a write into a chat's tree reads and writes the worktree, its private
//!   Git directory, the repository's `objects` and the folders of the chat
//!   branch's ref and reflog, the agent sandbox's own writable set;
//! - a write into the gate checkout reads and writes the checkout and its
//!   private Git directory;
//! - repository maintenance (`worktree`, `update-ref -d`, `pack-refs`,
//!   `config`) reads and writes the common Git directory, and the folder a
//!   worktree is made in or removed from;
//! - the creation of a chat's branch writes only the branch's folders;
//! - a run in a chat's app worktree whose Git names SeedDesk's Git LFS filter
//!   also reads and executes that git-lfs and writes the clone's `lfs`
//!   folder, where git-lfs keeps what it cleans.
//!
//! Widening a rule to the chat storage or the home folder would undo the
//! confinement without any test noticing: a new place is added to its rule
//! here, and only if the chat's own sandboxes can already reach it.

use super::{held_branch_folders, ChatGitPlaces, ConfinedGit, WORKSPACE_GIT_COMMAND_TIMEOUT};
use crate::workspace::{
    command::{bounded_command_output, BoundedCommandOutput, MAX_AUXILIARY_COMMAND_STDOUT_BYTES},
    Create, HeldDirectory,
};
use anyhow::{bail, Context, Result};
use seeddesk_agent_git::{AgentRepository, AgentTree, GitCommand, Leaf, Place, Scope};
use std::{
    fs::{File, OpenOptions},
    os::{fd::OwnedFd, unix::fs::OpenOptionsExt},
    path::Path,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TreeWrites {
    /// A chat's worktree on the branch `branch`: the worktree, its private
    /// directory, `objects` and the branch's folders.
    Chat {
        branch: String,
    },
    /// The gate checkout: the checkout and its private directory.
    GateCheckout,
    None,
}

#[derive(Debug)]
pub struct ChatGit {
    tree: AgentTree,
    writes: TreeWrites,
}

impl ChatGit {
    pub fn new(tree: AgentTree, writes: TreeWrites) -> Self {
        Self { tree, writes }
    }

    /// The chat host's form: the worktree `places` names, held from the
    /// folder that holds it, whose `.git` must be the pointer recorded when
    /// it was made.
    pub fn open(places: &ChatGitPlaces) -> Result<Self> {
        let repository = AgentRepository::open(&places.common)?;
        let mut tree = open_below(
            &repository,
            &places.worktree,
            Leaf::Recorded(&places.pointer),
        )?;
        if places.lfs {
            if let Some(program) = crate::asset_repositories::installed_git_lfs() {
                tree.name_lfs_filter(program);
            }
        }
        Ok(Self::new(
            tree,
            TreeWrites::Chat {
                branch: places.branch.clone(),
            },
        ))
    }

    /// Read-only open for the Mutator window: requires the private directory's `gitdir`
    /// back-pointer to match the recorded `worktree`.
    pub fn open_for_reading(common: &Path, worktree: &Path) -> Result<Self> {
        let repository = AgentRepository::open(common)?;
        let tree = open_below(&repository, worktree, Leaf::BackPointer)?;
        Ok(Self::new(tree, TreeWrites::None))
    }

    /// SeedDesk's own detached worktrees (flake hunt, asset builder, Release
    /// Gate): opens `worktree` of `common` by its back-pointer with
    /// [`TreeWrites::GateCheckout`], so writes reach only the worktree and its
    /// private Git directory.
    pub fn open_for_gate_checkout(common: &Path, worktree: &Path) -> Result<Self> {
        let repository = AgentRepository::open(common)?;
        let tree = open_below(&repository, worktree, Leaf::BackPointer)?;
        Ok(Self::new(tree, TreeWrites::GateCheckout))
    }

    pub fn tree(&self) -> &AgentTree {
        &self.tree
    }

    pub fn tree_mut(&mut self) -> &mut AgentTree {
        &mut self.tree
    }

    pub fn into_tree(self) -> AgentTree {
        self.tree
    }

    pub fn repository(&self) -> &AgentRepository {
        self.tree.repository()
    }

    pub fn output(
        &self,
        command: seeddesk_agent_git::Result<GitCommand>,
        description: &str,
    ) -> Result<BoundedCommandOutput> {
        let command = command.with_context(|| format!("prepare to {description}"))?;
        let verb = command.verb();
        if !verb.writes() && !verb.reads_work_tree() {
            return unconfined(command, description);
        }
        self.confined(&command, description, |git| {
            git.output(
                &command,
                description,
                WORKSPACE_GIT_COMMAND_TIMEOUT,
                MAX_AUXILIARY_COMMAND_STDOUT_BYTES,
            )
        })
    }

    pub fn streaming<T: Send + 'static>(
        &self,
        command: seeddesk_agent_git::Result<GitCommand>,
        description: &str,
        timeout: std::time::Duration,
        state: T,
        append: impl FnMut(&mut T, &[u8]) + Send + 'static,
    ) -> Result<(std::process::ExitStatus, T, Vec<u8>)> {
        let command = command.with_context(|| format!("prepare to {description}"))?;
        let verb = command.verb();
        if !verb.writes() && !verb.reads_work_tree() {
            return crate::workspace::command::streaming_command_stdout(
                &mut command.into_command(),
                description,
                timeout,
                state,
                append,
            );
        }
        self.confined(&command, description, |git| {
            git.streaming(&command, description, timeout, state, append)
        })
    }

    fn confined<R>(
        &self,
        command: &GitCommand,
        description: &str,
        run: impl FnOnce(&ConfinedGit<'_>) -> Result<R>,
    ) -> Result<R> {
        let verb = command.verb();
        let repository = self.repository();
        let includes = held_includes(repository)?;
        let lfs = self
            .tree
            .lfs_program()
            .map(|program| hold_path(program, "the git-lfs program"))
            .transpose()?;
        let objects;
        let branch_folders;
        // git-lfs stores each file it cleans below the clone's `lfs` folder,
        // its temporary folder first and then its object store, whenever a
        // read compares such a file; without that folder writable, a Git LFS
        // file whose recorded state looks stale reads as changed.
        let lfs_store = match &lfs {
            Some(_) => Some(
                HeldDirectory::open(repository.path(), "repository Git directory")?
                    .child("lfs", Create::IfMissing)?,
            ),
            None => None,
        };
        let rules = if !verb.writes() {
            "read-through-worktree"
        } else if verb.scope() == Scope::Repository && verb != seeddesk_agent_git::Verb::MergeTree {
            bail!(
                "{description}: SeedDesk runs repository maintenance through \
                 `maintenance_output`, not on a chat's tree"
            );
        } else {
            match &self.writes {
                TreeWrites::Chat { .. } => "chat-tree",
                TreeWrites::GateCheckout => "gate-checkout",
                TreeWrites::None => {
                    bail!("{description}: this chat's tree was opened for reading only")
                }
            }
        };
        let common = repository.descriptor();
        let mut git = ConfinedGit::new(rules);
        git.read(&common);
        for include in &includes {
            git.read(include);
        }
        if let Some(lfs) = &lfs {
            git.read_execute(lfs);
        }
        if let Some(store) = &lfs_store {
            git.write(store);
        }
        let worktree = self.tree.worktree_descriptor();
        let private = self.tree.private_descriptor();
        if !verb.writes() {
            git.read(&worktree);
        } else {
            git.write(&worktree).write(&private);
            if let TreeWrites::Chat { branch } = &self.writes {
                let held = HeldDirectory::open(repository.path(), "repository Git directory")?;
                objects = held.child("objects", Create::Never)?;
                branch_folders = held_branch_folders(repository.path(), branch)?;
                git.write(&objects)
                    .write(&branch_folders.0)
                    .write(&branch_folders.1);
            }
        }
        run(&git)
    }

    pub fn stdout(
        &self,
        command: seeddesk_agent_git::Result<GitCommand>,
        description: &str,
    ) -> Result<String> {
        successful_stdout(self.output(command, description)?, description)
    }

    /// Like [`Self::output`], but accumulates stdout with fallible allocation instead of the
    /// auxiliary byte ceiling.
    pub fn streaming_output(
        &self,
        command: seeddesk_agent_git::Result<GitCommand>,
        description: &str,
    ) -> Result<BoundedCommandOutput> {
        let (status, stdout, stderr) = self.streaming(
            command,
            description,
            WORKSPACE_GIT_COMMAND_TIMEOUT,
            Ok::<Vec<u8>, std::collections::TryReserveError>(Vec::new()),
            |state, chunk| {
                if let Ok(bytes) = state {
                    if let Err(error) = bytes.try_reserve(chunk.len()) {
                        *state = Err(error);
                    } else {
                        bytes.extend_from_slice(chunk);
                    }
                }
            },
        )?;
        let stdout = stdout.with_context(|| format!("Not enough memory to {description}"))?;
        Ok(BoundedCommandOutput {
            status,
            stdout,
            stderr,
        })
    }

    pub fn streaming_stdout(
        &self,
        command: seeddesk_agent_git::Result<GitCommand>,
        description: &str,
    ) -> Result<String> {
        successful_stdout(self.streaming_output(command, description)?, description)
    }
    pub fn head(&self) -> Result<String> {
        Ok(self
            .stdout(
                self.tree.head_rev_parse(&["--verify", "HEAD^{commit}"]),
                "read the commit a chat's worktree stands on",
            )?
            .trim()
            .to_owned())
    }

    pub fn head_if_born(&self) -> Result<Option<String>> {
        let description = "read the commit a chat's worktree stands on";
        let output = self.output(
            self.tree
                .head_rev_parse(&["--verify", "--quiet", "HEAD^{commit}"]),
            description,
        )?;
        match output.status.code() {
            Some(0) => Ok(Some(
                successful_stdout(output, description)?.trim().to_owned(),
            )),
            Some(1) => Ok(None),
            _ => bail!(
                "{description} failed with {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        }
    }

    /// Every submodule name `.gitmodules` gives in this worktree, its index
    /// and its `HEAD`, the three places Git reads it from, for a merge
    /// ([`seeddesk_agent_git::AgentTree::merge`]).
    pub fn submodule_names(&self) -> Result<Vec<String>> {
        let mut names = std::collections::BTreeSet::new();
        if let Some(text) = self.tree.worktree_gitmodules()? {
            names.extend(seeddesk_agent_git::submodule_names(&text));
        }
        let staged = self.stdout(
            self.tree.ls_files(&["--stage", "-z", "--", ".gitmodules"]),
            "find the staged .gitmodules",
        )?;
        let mut blobs = staged
            .split('\0')
            .filter_map(|record| record.split_whitespace().nth(1))
            .filter(|oid| seeddesk_agent_git::is_full_object_id(oid))
            .map(str::to_owned)
            .collect::<Vec<_>>();
        if let Some(head) = self.head_if_born()? {
            blobs.push(format!("{head}:.gitmodules"));
        }
        for blob in blobs {
            let output = self.output(
                self.repository().cat_file(&["blob", &blob]),
                "read a .gitmodules",
            )?;
            if output.status.success() {
                names.extend(seeddesk_agent_git::submodule_names(&output.stdout));
            }
        }
        Ok(names.into_iter().collect())
    }

    pub fn succeeds(
        &self,
        command: seeddesk_agent_git::Result<GitCommand>,
        description: &str,
    ) -> Result<bool> {
        yes_or_no(self.output(command, description)?, description)
    }
}

impl seeddesk_workflow::chat_range::GitReads for ChatGit {
    /// Routes `HEAD` and `MERGE_HEAD` through the private dir and all other names through the
    /// common Git dir; only worktree comparisons read the worktree.
    fn read(&self, arguments: &[&str]) -> Result<seeddesk_workflow::chat_range::GitAnswer> {
        let (subcommand, rest) = arguments
            .split_first()
            .context("a Git read names no command")?;
        if *subcommand == "--version" {
            let version = seeddesk_agent_git::git_version()?;
            return Ok(seeddesk_workflow::chat_range::GitAnswer {
                code: Some(0),
                stdout: version.into_bytes(),
            });
        }
        let resolved = self.resolve_private_names(rest)?;
        let rest = resolved.iter().map(String::as_str).collect::<Vec<_>>();
        let repository = self.repository();
        let command = match *subcommand {
            "rev-parse" => repository.rev_parse(&rest),
            "merge-base" => repository.merge_base(&rest),
            "cat-file" => repository.cat_file(&rest),
            "ls-tree" => repository.ls_tree(&rest),
            "diff-tree" => repository.diff_tree(&rest),
            "rev-list" => repository.rev_list(&rest),
            "for-each-ref" => repository.for_each_ref(&rest),
            "show-ref" => repository.show_ref(&rest),
            "log" => repository.log(&rest),
            "show" => repository.show(&rest),
            "status" => self.tree.status(&rest),
            "ls-files" => self.tree.ls_files(&rest),
            "diff-index" => self.tree.diff_index(&rest),
            "diff-files" => self.tree.diff_files(&rest),
            "diff" if commits_named(&rest) >= 2 => {
                // Two commits compare trees: no work tree is read.
                let mut tree_diff = vec!["-r"];
                tree_diff.extend(&rest);
                repository.diff_tree(&tree_diff)
            }
            "diff" => self.tree.diff(&rest),
            other => bail!("SeedDesk does not read a chat's tree with git {other}"),
        };
        let output = self.streaming_output(command, "read a chat's Git history")?;
        Ok(seeddesk_workflow::chat_range::GitAnswer {
            code: output.status.code(),
            stdout: output.stdout,
        })
    }
}

impl ChatGit {
    /// `arguments` with `HEAD` and `MERGE_HEAD` in each revision replaced by
    /// the commit the private directory names, so the common Git directory,
    /// whose own `HEAD` is the checkout's, never answers for them.
    fn resolve_private_names(&self, arguments: &[&str]) -> Result<Vec<String>> {
        let mut resolved = Vec::with_capacity(arguments.len());
        let mut head = None;
        let mut merge_head = None;
        let mut after_separator = false;
        for argument in arguments {
            if *argument == "--" {
                after_separator = true;
            }
            if after_separator || argument.starts_with('-') {
                resolved.push((*argument).to_owned());
                continue;
            }
            let mut text = (*argument).to_owned();
            if text.contains("MERGE_HEAD") && !text.contains("/MERGE_HEAD") {
                if merge_head.is_none() {
                    merge_head = Some(self.private_commit("MERGE_HEAD")?);
                }
                text = text.replace("MERGE_HEAD", merge_head.as_deref().unwrap_or_default());
            }
            if names_head(&text) {
                if head.is_none() {
                    head = Some(self.private_commit("HEAD")?);
                }
                text = replace_head(&text, head.as_deref().unwrap_or_default());
            }
            resolved.push(text);
        }
        Ok(resolved)
    }

    /// The commit `name`, `HEAD` or `MERGE_HEAD`, names in the private
    /// directory, or the name itself when it names none, so Git answers
    /// for a missing one as it would.
    fn private_commit(&self, name: &str) -> Result<String> {
        let expression = format!("{name}^{{commit}}");
        let output = self.output(
            self.tree
                .head_rev_parse(&["--verify", "--quiet", &expression]),
            "read a chat's worktree HEAD",
        )?;
        if !output.status.success() {
            return Ok(format!(
                "refs/seeddesk/missing-{}",
                name.to_ascii_lowercase()
            ));
        }
        Ok(String::from_utf8(output.stdout)
            .context("a chat's HEAD is not UTF-8")?
            .trim()
            .to_owned())
    }
}

fn commits_named(arguments: &[&str]) -> usize {
    arguments
        .iter()
        .take_while(|argument| **argument != "--")
        .filter(|argument| !argument.starts_with('-'))
        .count()
}

fn names_head(revision: &str) -> bool {
    head_positions(revision).next().is_some()
}

fn head_positions(revision: &str) -> impl Iterator<Item = usize> + '_ {
    revision.match_indices("HEAD").filter_map(move |(at, _)| {
        let before = revision[..at].chars().next_back();
        let after = revision[at + 4..].chars().next();
        // `main-worktree/HEAD` and `worktrees/<name>/HEAD` name another
        // worktree's, and `ORIG_HEAD` or `FETCH_HEAD` another name.
        let word = |c: Option<char>| {
            c.is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '/' | '-'))
        };
        (!word(before) && !word(after)).then_some(at)
    })
}

fn replace_head(revision: &str, commit: &str) -> String {
    let positions = head_positions(revision).collect::<Vec<_>>();
    let mut replaced = String::with_capacity(revision.len() + commit.len());
    let mut last = 0;
    for at in positions {
        replaced.push_str(&revision[last..at]);
        replaced.push_str(commit);
        last = at + 4;
    }
    replaced.push_str(&revision[last..]);
    replaced
}

fn open_below(repository: &AgentRepository, worktree: &Path, leaf: Leaf<'_>) -> Result<AgentTree> {
    let folder_path = worktree
        .parent()
        .with_context(|| format!("the worktree {} has no folder", worktree.display()))?;
    let name = worktree
        .file_name()
        .with_context(|| format!("the worktree {} has no name", worktree.display()))?;
    let folder = HeldDirectory::open(folder_path, "folder of a worktree")?;
    Ok(AgentTree::open(
        repository,
        Place::Below {
            folder: folder.descriptor(),
            folder_path,
            name,
        },
        leaf,
    )?)
}

/// Run `command` in the auxiliary containment as it is: a command without a
/// work tree, which opens no name an agent can swap.
fn unconfined(command: GitCommand, description: &str) -> Result<BoundedCommandOutput> {
    let mut command = command.into_command();
    bounded_command_output(
        &mut command,
        description,
        WORKSPACE_GIT_COMMAND_TIMEOUT,
        MAX_AUXILIARY_COMMAND_STDOUT_BYTES,
    )
}

pub fn repository_output(
    command: seeddesk_agent_git::Result<GitCommand>,
    description: &str,
) -> Result<BoundedCommandOutput> {
    let command = command.with_context(|| format!("prepare to {description}"))?;
    let verb = command.verb();
    if verb.writes() || verb.reads_work_tree() {
        bail!("{description}: git {verb:?} runs only confined to a chat's places");
    }
    unconfined(command, description)
}

pub fn repository_stdout(
    command: seeddesk_agent_git::Result<GitCommand>,
    description: &str,
) -> Result<String> {
    successful_stdout(repository_output(command, description)?, description)
}

pub fn repository_succeeds(
    command: seeddesk_agent_git::Result<GitCommand>,
    description: &str,
) -> Result<bool> {
    yes_or_no(repository_output(command, description)?, description)
}

/// Confines a repository maintenance command (`worktree`, `update-ref`, `pack-refs`, `config`) to
/// the common Git dir, plus `folder` when creating or removing a worktree.
pub fn maintenance_output(
    repository: &AgentRepository,
    command: seeddesk_agent_git::Result<GitCommand>,
    folder: Option<&HeldDirectory>,
    description: &str,
) -> Result<BoundedCommandOutput> {
    maintenance_output_with_leases(repository, command, folder, &[], description)
}

pub fn maintenance_output_with_leases(
    repository: &AgentRepository,
    command: seeddesk_agent_git::Result<GitCommand>,
    folder: Option<&HeldDirectory>,
    leases: &[&seeddesk_core::lock_diagnostics::HeldFlock],
    description: &str,
) -> Result<BoundedCommandOutput> {
    let command = command.with_context(|| format!("prepare to {description}"))?;
    if command.verb().scope() != Scope::Repository {
        bail!("{description}: repository maintenance runs without a worktree");
    }
    // A command that adds, removes or prunes a worktree holds the
    // repository's worktree administration lock for its lifetime, as every
    // such Git run of SeedDesk does.
    let administration = matches!(
        command.verb(),
        seeddesk_agent_git::Verb::WorktreeAdd
            | seeddesk_agent_git::Verb::WorktreeRemove
            | seeddesk_agent_git::Verb::WorktreePrune
    )
    .then(|| seeddesk_core::lock_diagnostics::git_worktree_administration_lock(repository.path()))
    .transpose()
    .context("hold the repository's worktree administration lock")?;
    let mut all_leases = leases.to_vec();
    all_leases.extend(administration.as_ref());
    let includes = held_includes(repository)?;
    let common = HeldDirectory::open(repository.path(), "repository Git directory")?;
    let mut git = ConfinedGit::new("repository-maintenance");
    git.write(&common).leases(&all_leases);
    for include in &includes {
        git.read(include);
    }
    if let Some(folder) = folder {
        git.write(folder);
    }
    git.output(
        &command,
        description,
        WORKSPACE_GIT_COMMAND_TIMEOUT,
        MAX_AUXILIARY_COMMAND_STDOUT_BYTES,
    )
}

/// Run `command`, the `update-ref` that creates the chat's branch `branch`
/// in `repository`, confined to the branch's reference and reflog folders.
pub fn branch_creation_output(
    repository: &AgentRepository,
    branch: &str,
    command: seeddesk_agent_git::Result<GitCommand>,
    description: &str,
) -> Result<BoundedCommandOutput> {
    let command = command.with_context(|| format!("prepare to {description}"))?;
    let includes = held_includes(repository)?;
    let (references, reflogs) = held_branch_folders(repository.path(), branch)?;
    let common = repository.descriptor();
    let mut git = ConfinedGit::new("chat-branch-creation");
    git.read(&common);
    for include in &includes {
        git.read(include);
    }
    git.write(&references).write(&reflogs);
    git.output(
        &command,
        description,
        WORKSPACE_GIT_COMMAND_TIMEOUT,
        MAX_AUXILIARY_COMMAND_STDOUT_BYTES,
    )
}

/// Each file the repository's host-only configuration includes, held for a
/// read rule: Git stops at an include it cannot read.
fn held_includes(repository: &AgentRepository) -> Result<Vec<OwnedFd>> {
    repository
        .included_configuration_files()?
        .iter()
        .map(|file| hold_path(file, "an included Git configuration file"))
        .collect()
}

fn hold_path(path: &Path, label: &str) -> Result<OwnedFd> {
    let file: File = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_CLOEXEC)
        .open(path)
        .with_context(|| format!("hold {label} {}", path.display()))?;
    Ok(file.into())
}

fn successful_stdout(output: BoundedCommandOutput, description: &str) -> Result<String> {
    if !output.status.success() {
        bail!(
            "{description} failed with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    String::from_utf8(output.stdout).with_context(|| format!("{description} answered non-UTF-8"))
}

fn yes_or_no(output: BoundedCommandOutput, description: &str) -> Result<bool> {
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => bail!(
            "{description} failed with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ),
    }
}
