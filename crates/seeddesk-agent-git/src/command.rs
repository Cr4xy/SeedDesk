//! The fixed vocabulary of Git commands and the environment each runs with.

use crate::{AgentRepository, AgentTree, Error, Result};
use std::{ffi::OsString, os::unix::ffi::OsStrExt, path::Path, process::Command};

pub const GIT_PATH: &str = "/usr/bin/git";

/// Global git config is disabled, so app worktrees inject these via name_lfs_filter so stale-stat
/// LFS files do not read as changed.
pub const LFS_FILTER_SETTINGS: [(&str, &str); 4] = [
    ("filter.lfs.process", "git-lfs filter-process"),
    ("filter.lfs.clean", "git-lfs clean -- %f"),
    ("filter.lfs.smudge", "git-lfs smudge -- %f"),
    ("filter.lfs.required", "false"),
];

/// Passed via GIT_CONFIG_COUNT so child git processes inherit them: disables repo-configured
/// external programs, background writers, and nested repo lookup. Review at each Git upgrade on
/// supported distributions.
pub const SETTINGS: [(&str, &str); 23] = [
    ("core.fsmonitor", "false"),
    ("core.hooksPath", "/dev/null"),
    ("core.attributesFile", "/dev/null"),
    ("core.excludesFile", "/dev/null"),
    ("core.pager", "cat"),
    ("sequence.editor", "true"),
    // Empty clears the list of credential helpers.
    ("credential.helper", ""),
    ("core.askPass", ""),
    ("core.sshCommand", ""),
    ("protocol.allow", "never"),
    ("commit.gpgSign", "false"),
    ("tag.gpgSign", "false"),
    ("log.showSignature", "false"),
    ("merge.verifySignatures", "false"),
    ("gpg.program", "false"),
    ("submodule.recurse", "false"),
    ("status.submoduleSummary", "false"),
    ("diff.submodule", "short"),
    ("gc.auto", "0"),
    ("maintenance.auto", "false"),
    ("rerere.enabled", "false"),
    ("rerere.autoUpdate", "false"),
    // A read never takes the index lock beside a merge.
    ("diff.autoRefreshIndex", "false"),
];

const FIXED_ENVIRONMENT: [(&str, &str); 6] = [
    ("GIT_CONFIG_NOSYSTEM", "1"),
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ("GIT_ATTR_NOSYSTEM", "1"),
    ("GIT_NO_REPLACE_OBJECTS", "1"),
    ("GIT_TERMINAL_PROMPT", "0"),
    ("GIT_EDITOR", "true"),
];

/// Remove every inherited variable whose name starts with `GIT_`, and
/// `SSH_ASKPASS`, from `command`'s environment: each could name another
/// repository, configuration or program.
pub fn remove_git_environment(command: &mut Command) {
    for (name, _) in std::env::vars_os() {
        let bytes = name.as_bytes();
        if bytes.starts_with(b"GIT_") || bytes == b"SSH_ASKPASS" {
            command.env_remove(name);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// `GIT_DIR` is the common Git directory: no private directory, no work
    /// tree. Every shared name (`main`, another chat's branch, a ref below
    /// `refs/seeddesk/`) is resolved here.
    Repository,
    /// `GIT_DIR` is the worktree's private directory, with no work tree.
    Private,
    /// `GIT_DIR` is the private directory and `GIT_WORK_TREE` the worktree.
    WorkTree,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Positional {
    /// Revisions, names and values; none starting with `-`.
    Free,
    /// `HEAD` or `MERGE_HEAD`, peeled or not, before `--`.
    Head,
    /// A full object id or `HEAD` before `--`; paths after it.
    Commits,
    Nothing,
}

/// One command of the vocabulary. A new need adds a verb here, its row in
/// [`Verb::definition`], and its row in the vocabulary test.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Verb {
    RevParse,
    MergeBase,
    CatFile,
    LsTree,
    DiffTree,
    RevList,
    ForEachRef,
    ShowRef,
    Log,
    Show,
    HashObject,
    MergeTree,
    UpdateRef,
    PackRefs,
    Config,
    WorktreeAdd,
    WorktreeRemove,
    WorktreePrune,
    WorktreeList,
    HeadRevParse,
    SymbolicRef,
    SetSymbolicRef,
    Status,
    Diff,
    DiffIndex,
    DiffFiles,
    LsFiles,
    UntrackedDiff,
    Merge,
    MergeAbort,
    Reset,
    Checkout,
    ReadTree,
    Clean,
}

struct Definition {
    words: &'static [&'static str],
    scope: Scope,
    writes: bool,
    fixed: &'static [&'static str],
    refused: &'static [&'static str],
    /// Short option letters refused, alone or in a cluster.
    refused_short: &'static [char],
    positional: Positional,
}

/// Options no command takes: each starts a program, looks inside a nested
/// repository, names another repository or writes somewhere SeedDesk did not
/// name.
const ALWAYS_REFUSED: &[&str] = &[
    "--recurse-submodules",
    "--ext-diff",
    "--textconv",
    "--filters",
    "--output",
    "--submodule",
    "--ignore-submodules",
    "--exec",
    "--upload-pack",
    "--receive-pack",
    "--autostash",
    "--git-dir",
    "--work-tree",
    "--open-files-in-pager",
    "--show-signature",
    "--verify-signatures",
    "--gpg-sign",
    "--strategy",
    "--path",
    "--rerere-autoupdate",
];

const NO_DIFF_PROGRAMS: &[&str] = &["--no-ext-diff", "--no-textconv"];

impl Verb {
    pub const ALL: [Verb; 34] = [
        Verb::RevParse,
        Verb::MergeBase,
        Verb::CatFile,
        Verb::LsTree,
        Verb::DiffTree,
        Verb::RevList,
        Verb::ForEachRef,
        Verb::ShowRef,
        Verb::Log,
        Verb::Show,
        Verb::HashObject,
        Verb::MergeTree,
        Verb::UpdateRef,
        Verb::PackRefs,
        Verb::Config,
        Verb::WorktreeAdd,
        Verb::WorktreeRemove,
        Verb::WorktreePrune,
        Verb::WorktreeList,
        Verb::HeadRevParse,
        Verb::SymbolicRef,
        Verb::SetSymbolicRef,
        Verb::Status,
        Verb::Diff,
        Verb::DiffIndex,
        Verb::DiffFiles,
        Verb::LsFiles,
        Verb::UntrackedDiff,
        Verb::Merge,
        Verb::MergeAbort,
        Verb::Reset,
        Verb::Checkout,
        Verb::ReadTree,
        Verb::Clean,
    ];

    fn definition(self) -> Definition {
        let repository_read = |words, fixed| Definition {
            words,
            scope: Scope::Repository,
            writes: false,
            fixed,
            refused: &[],
            refused_short: &[],
            positional: Positional::Free,
        };
        let repository_write = |words, fixed| Definition {
            writes: true,
            ..repository_read(words, fixed)
        };
        let work_read = |words, fixed| Definition {
            words,
            scope: Scope::WorkTree,
            writes: false,
            fixed,
            refused: &[],
            refused_short: &[],
            positional: Positional::Commits,
        };
        let work_write = |words, fixed| Definition {
            writes: true,
            ..work_read(words, fixed)
        };
        match self {
            Verb::RevParse => repository_read(&["rev-parse"], &[]),
            Verb::MergeBase => repository_read(&["merge-base"], &[]),
            Verb::CatFile => repository_read(&["cat-file"], &[]),
            Verb::LsTree => repository_read(&["ls-tree"], &[]),
            Verb::DiffTree => repository_read(&["diff-tree"], NO_DIFF_PROGRAMS),
            Verb::RevList => repository_read(&["rev-list"], &[]),
            Verb::ForEachRef => repository_read(&["for-each-ref"], &[]),
            Verb::ShowRef => repository_read(&["show-ref"], &[]),
            Verb::Log => repository_read(&["log"], NO_DIFF_PROGRAMS),
            Verb::Show => repository_read(&["show"], NO_DIFF_PROGRAMS),
            Verb::HashObject => Definition {
                refused: &["--write", "--stdin-paths", "--literally"],
                refused_short: &['w'],
                ..repository_read(&["hash-object"], &["--no-filters"])
            },
            Verb::MergeTree => repository_write(&["merge-tree"], &[]),
            Verb::UpdateRef => repository_write(&["update-ref"], &[]),
            Verb::PackRefs => repository_write(&["pack-refs"], &[]),
            Verb::Config => Definition {
                refused: &[
                    "--global",
                    "--system",
                    "--worktree",
                    "--local",
                    "--file",
                    "--blob",
                ],
                refused_short: &['f'],
                ..repository_write(&["config"], &[])
            },
            Verb::WorktreeAdd => repository_write(&["worktree", "add"], &[]),
            Verb::WorktreeRemove => repository_write(&["worktree", "remove"], &[]),
            Verb::WorktreePrune => repository_write(&["worktree", "prune"], &[]),
            Verb::WorktreeList => repository_read(&["worktree", "list"], &[]),
            Verb::HeadRevParse => Definition {
                scope: Scope::Private,
                positional: Positional::Head,
                ..repository_read(&["rev-parse"], &[])
            },
            Verb::SymbolicRef => Definition {
                scope: Scope::Private,
                positional: Positional::Head,
                ..repository_read(&["symbolic-ref"], &[])
            },
            Verb::SetSymbolicRef => Definition {
                scope: Scope::Private,
                refused: &["--delete"],
                refused_short: &['d'],
                ..repository_write(&["symbolic-ref"], &[])
            },
            Verb::Status => work_read(&["status"], &["--ignore-submodules=dirty"]),
            Verb::Diff => work_read(
                &["diff"],
                &[
                    "--ignore-submodules=dirty",
                    "--no-ext-diff",
                    "--no-textconv",
                ],
            ),
            Verb::DiffIndex => work_read(
                &["diff-index"],
                &[
                    "--ignore-submodules=dirty",
                    "--no-ext-diff",
                    "--no-textconv",
                ],
            ),
            Verb::DiffFiles => work_read(
                &["diff-files"],
                &[
                    "--ignore-submodules=dirty",
                    "--no-ext-diff",
                    "--no-textconv",
                ],
            ),
            Verb::LsFiles => Definition {
                refused: &["--modified"],
                refused_short: &['m'],
                ..work_read(&["ls-files"], &[])
            },
            Verb::UntrackedDiff => {
                work_read(&["diff"], &["--no-index", "--no-ext-diff", "--no-textconv"])
            }
            Verb::Merge => Definition {
                refused_short: &['s', 'S', 'e'],
                refused: &["--edit", "--squash", "--continue", "--abort", "--quit"],
                ..work_write(&["merge"], &["--no-autostash"])
            },
            Verb::MergeAbort => Definition {
                positional: Positional::Nothing,
                ..work_write(&["merge", "--abort"], &[])
            },
            Verb::Reset => Definition {
                refused_short: &['p'],
                refused: &["--patch"],
                ..work_write(&["reset"], &[])
            },
            Verb::Checkout => Definition {
                refused_short: &['p', 'b', 'B'],
                refused: &["--patch", "--orphan"],
                ..work_write(&["checkout"], &[])
            },
            Verb::ReadTree => work_write(&["read-tree"], &[]),
            Verb::Clean => Definition {
                refused_short: &['i'],
                refused: &["--interactive"],
                ..work_write(&["clean"], &[])
            },
        }
    }

    pub fn scope(self) -> Scope {
        self.definition().scope
    }

    /// Whether this verb writes: a write in a chat's places is confined by
    /// its caller wherever the kernel offers it.
    pub fn writes(self) -> bool {
        self.definition().writes
    }

    /// Whether this verb opens the worktree by name: its caller confines it
    /// wherever the kernel offers it, reads included.
    pub fn reads_work_tree(self) -> bool {
        self.scope() == Scope::WorkTree
    }

    pub fn fixed_arguments(self) -> Vec<&'static str> {
        let definition = self.definition();
        definition
            .words
            .iter()
            .chain(definition.fixed)
            .copied()
            .collect()
    }

    /// Whether this verb makes commits, and so needs an identity.
    fn makes_commits(self) -> bool {
        matches!(self, Verb::Merge)
    }

    fn check(self, arguments: &[&str]) -> Result<()> {
        let definition = self.definition();
        let refuse = |argument: &str, why: &str| {
            Err(Error::new(format!(
                "SeedDesk does not run git {} with {argument:?}: {why}",
                definition.words.join(" ")
            )))
        };
        let mut after_separator = false;
        for argument in arguments {
            if after_separator {
                if definition.positional == Positional::Nothing {
                    return refuse(argument, "it takes no arguments");
                }
                continue;
            }
            if *argument == "--" {
                after_separator = true;
                continue;
            }
            if let Some(long) = argument.strip_prefix("--") {
                let name = long.split('=').next().unwrap_or_default();
                let refused = |list: &[&str]| {
                    list.iter()
                        .any(|refused| name == refused.trim_start_matches('-'))
                };
                if refused(ALWAYS_REFUSED) || refused(definition.refused) {
                    return refuse(argument, "that option is not in its vocabulary");
                }
                continue;
            }
            if let Some(short) = argument.strip_prefix('-') {
                if !short.is_empty() {
                    if short
                        .chars()
                        .any(|letter| definition.refused_short.contains(&letter))
                    {
                        return refuse(argument, "that option is not in its vocabulary");
                    }
                    continue;
                }
            }
            let positional_ok = match definition.positional {
                Positional::Free => !argument.starts_with('-'),
                Positional::Head => is_head_expression(argument),
                Positional::Commits => *argument == "HEAD" || is_full_object_id(argument),
                Positional::Nothing => false,
            };
            if !positional_ok {
                return refuse(
                    argument,
                    match definition.positional {
                        Positional::Commits => {
                            "a command in a worktree names commits only by full object id or HEAD"
                        }
                        Positional::Head => "it reads only HEAD",
                        _ => "that argument is not in its vocabulary",
                    },
                );
            }
        }
        Ok(())
    }
}

pub fn is_full_object_id(text: &str) -> bool {
    matches!(text.len(), 40 | 64)
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn is_head_expression(text: &str) -> bool {
    let base = text.split('^').next().unwrap_or_default();
    let peel = &text[base.len()..];
    matches!(base, "HEAD" | "MERGE_HEAD") && matches!(peel, "" | "^{commit}" | "^{tree}" | "^{}")
}

/// A Git command of the vocabulary, with its repository named and its
/// environment set. Its caller runs it, confining it where [`Verb::writes`]
/// or [`Verb::reads_work_tree`] says so.
#[derive(Debug)]
pub struct GitCommand {
    verb: Verb,
    command: Command,
}

impl GitCommand {
    pub fn verb(&self) -> Verb {
        self.verb
    }

    pub fn command(&self) -> &Command {
        &self.command
    }

    /// Only for stdio and runner settings; never add arguments here (bypasses vocabulary checks).
    pub fn command_mut(&mut self) -> &mut Command {
        &mut self.command
    }

    pub fn into_command(self) -> Command {
        self.command
    }
}

/// What `git --version` answers, which a merge's record keeps. It reads no
/// repository and no configuration.
pub fn git_version() -> Result<String> {
    let mut command = Command::new(GIT_PATH);
    remove_git_environment(&mut command);
    let output = command
        .current_dir("/")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|error| Error::io("run git --version", error))?;
    if !output.status.success() {
        return Err(Error::new(format!(
            "git --version failed with {}",
            output.status
        )));
    }
    String::from_utf8(output.stdout).map_err(|_| Error::new("git --version answered non-UTF-8"))
}

/// Build `verb` with `arguments` for `git_dir`, `common` and `work_tree`.
#[allow(clippy::too_many_arguments)]
fn build(
    verb: Verb,
    git_dir: &Path,
    common: &Path,
    work_tree: Option<&Path>,
    lfs: Option<&Path>,
    extra_settings: &[(String, String)],
    leading: &[OsString],
    arguments: &[&str],
) -> Result<GitCommand> {
    verb.check(arguments)?;
    let mut command = Command::new(GIT_PATH);
    remove_git_environment(&mut command);
    // Git never takes its working directory for a repository or a work tree.
    command.current_dir("/");
    command
        .env("GIT_DIR", git_dir)
        .env("GIT_COMMON_DIR", common);
    if let Some(work_tree) = work_tree {
        command.env("GIT_WORK_TREE", work_tree);
    }
    command.envs(FIXED_ENVIRONMENT);
    if !verb.writes() {
        command.env("GIT_OPTIONAL_LOCKS", "0");
    }
    let mut settings = SETTINGS
        .iter()
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect::<Vec<_>>();
    if let Some(program) = lfs {
        settings.extend(lfs_filter_settings(program));
    }
    settings.extend(extra_settings.iter().cloned());
    command.env("GIT_CONFIG_COUNT", settings.len().to_string());
    for (index, (key, value)) in settings.into_iter().enumerate() {
        command
            .env(format!("GIT_CONFIG_KEY_{index}"), key)
            .env(format!("GIT_CONFIG_VALUE_{index}"), value);
    }
    // Read afresh for every commit, so an identity the person sets while
    // SeedDesk runs is used at once.
    if verb.makes_commits() {
        command.envs(crate::PersonIdentity::read().environment());
    }
    command
        .args(verb.fixed_arguments())
        .args(leading)
        .args(arguments);
    Ok(GitCommand { verb, command })
}

/// The submodule names a `.gitmodules` file's text gives (`[submodule "<name>"]`),
/// as Git reads it, for [`AgentTree::merge`]. A text Git could not read gives
/// none, as it gives Git none.
pub fn submodule_names(gitmodules: &[u8]) -> Vec<String> {
    let Ok(entries) = crate::config::parse(gitmodules, Path::new(".gitmodules")) else {
        return Vec::new();
    };
    let mut names = entries
        .into_iter()
        .filter(|entry| entry.section == "submodule")
        .filter_map(|entry| entry.subsection)
        .filter(|name| !name.is_empty() && !name.chars().any(|c| c.is_control()))
        .collect::<Vec<_>>();
    names.sort();
    names.dedup();
    names
}

/// [`LFS_FILTER_SETTINGS`] with `git-lfs` replaced by `program`, quoted for
/// the shell Git runs a filter with.
pub fn lfs_filter_settings(program: &Path) -> Vec<(String, String)> {
    let quoted = format!("'{}'", program.to_string_lossy().replace('\'', "'\\''"));
    LFS_FILTER_SETTINGS
        .iter()
        .map(|(key, value)| {
            let value = match value.strip_prefix("git-lfs") {
                Some(rest) => format!("{quoted}{rest}"),
                None => value.to_string(),
            };
            (key.to_string(), value)
        })
        .collect()
}

impl AgentRepository {
    fn command(&self, verb: Verb, leading: &[OsString], arguments: &[&str]) -> Result<GitCommand> {
        debug_assert_eq!(verb.scope(), Scope::Repository);
        build(
            verb,
            self.path(),
            self.path(),
            None,
            None,
            &[],
            leading,
            arguments,
        )
    }

    pub fn rev_parse(&self, arguments: &[&str]) -> Result<GitCommand> {
        self.command(Verb::RevParse, &[], arguments)
    }

    pub fn merge_base(&self, arguments: &[&str]) -> Result<GitCommand> {
        self.command(Verb::MergeBase, &[], arguments)
    }

    pub fn cat_file(&self, arguments: &[&str]) -> Result<GitCommand> {
        self.command(Verb::CatFile, &[], arguments)
    }

    pub fn ls_tree(&self, arguments: &[&str]) -> Result<GitCommand> {
        self.command(Verb::LsTree, &[], arguments)
    }

    pub fn diff_tree(&self, arguments: &[&str]) -> Result<GitCommand> {
        self.command(Verb::DiffTree, &[], arguments)
    }

    pub fn rev_list(&self, arguments: &[&str]) -> Result<GitCommand> {
        self.command(Verb::RevList, &[], arguments)
    }

    pub fn for_each_ref(&self, arguments: &[&str]) -> Result<GitCommand> {
        self.command(Verb::ForEachRef, &[], arguments)
    }

    pub fn show_ref(&self, arguments: &[&str]) -> Result<GitCommand> {
        self.command(Verb::ShowRef, &[], arguments)
    }

    pub fn log(&self, arguments: &[&str]) -> Result<GitCommand> {
        self.command(Verb::Log, &[], arguments)
    }

    pub fn show(&self, arguments: &[&str]) -> Result<GitCommand> {
        self.command(Verb::Show, &[], arguments)
    }

    /// `hash-object` of standard input, never written and never filtered.
    pub fn hash_object(&self, arguments: &[&str]) -> Result<GitCommand> {
        self.command(Verb::HashObject, &[], arguments)
    }

    /// `merge-tree`, which writes the merged trees into `objects`.
    pub fn merge_tree(&self, arguments: &[&str]) -> Result<GitCommand> {
        self.command(Verb::MergeTree, &[], arguments)
    }

    pub fn update_ref(&self, arguments: &[&str]) -> Result<GitCommand> {
        self.command(Verb::UpdateRef, &[], arguments)
    }

    pub fn pack_refs(&self, arguments: &[&str]) -> Result<GitCommand> {
        self.command(Verb::PackRefs, &[], arguments)
    }

    /// `config --file <common>/config`: the repository's own configuration
    /// file and nothing else.
    pub fn config(&self, arguments: &[&str]) -> Result<GitCommand> {
        let file = self.path().join("config");
        self.command(
            Verb::Config,
            &[OsString::from("--file"), file.into_os_string()],
            arguments,
        )
    }

    pub fn worktree_add(&self, arguments: &[&str]) -> Result<GitCommand> {
        self.command(Verb::WorktreeAdd, &[], arguments)
    }

    pub fn worktree_remove(&self, arguments: &[&str]) -> Result<GitCommand> {
        self.command(Verb::WorktreeRemove, &[], arguments)
    }

    pub fn worktree_prune(&self, arguments: &[&str]) -> Result<GitCommand> {
        self.command(Verb::WorktreePrune, &[], arguments)
    }

    pub fn worktree_list(&self, arguments: &[&str]) -> Result<GitCommand> {
        self.command(Verb::WorktreeList, &[], arguments)
    }
}

impl AgentTree {
    fn private_command(&self, verb: Verb, arguments: &[&str]) -> Result<GitCommand> {
        debug_assert_eq!(verb.scope(), Scope::Private);
        build(
            verb,
            self.private_path(),
            self.repository().path(),
            None,
            None,
            &[],
            &[],
            arguments,
        )
    }

    fn work_command(&self, verb: Verb, arguments: &[&str]) -> Result<GitCommand> {
        self.work_command_with(verb, &[], arguments)
    }

    fn work_command_with(
        &self,
        verb: Verb,
        settings: &[(String, String)],
        arguments: &[&str],
    ) -> Result<GitCommand> {
        debug_assert_eq!(verb.scope(), Scope::WorkTree);
        self.check_in_place()?;
        build(
            verb,
            self.private_path(),
            self.repository().path(),
            Some(self.worktree_path()),
            self.lfs_program(),
            settings,
            &[],
            arguments,
        )
    }

    pub fn head_rev_parse(&self, arguments: &[&str]) -> Result<GitCommand> {
        self.private_command(Verb::HeadRevParse, arguments)
    }

    pub fn symbolic_ref(&self, arguments: &[&str]) -> Result<GitCommand> {
        self.private_command(Verb::SymbolicRef, arguments)
    }

    pub fn set_symbolic_ref(&self, reference: &str, reason: &str) -> Result<GitCommand> {
        if !reference.starts_with("refs/heads/") {
            return Err(Error::new(format!(
                "SeedDesk points a worktree's HEAD only at a branch, not {reference:?}"
            )));
        }
        if reason.starts_with('-') {
            return Err(Error::new(format!(
                "a reason for moving HEAD must not start with '-': {reason:?}"
            )));
        }
        self.private_command(Verb::SetSymbolicRef, &["-m", reason, "HEAD", reference])
    }

    pub fn status(&self, arguments: &[&str]) -> Result<GitCommand> {
        self.work_command(Verb::Status, arguments)
    }

    pub fn diff(&self, arguments: &[&str]) -> Result<GitCommand> {
        self.work_command(Verb::Diff, arguments)
    }

    pub fn diff_index(&self, arguments: &[&str]) -> Result<GitCommand> {
        self.work_command(Verb::DiffIndex, arguments)
    }

    pub fn diff_files(&self, arguments: &[&str]) -> Result<GitCommand> {
        self.work_command(Verb::DiffFiles, arguments)
    }

    pub fn ls_files(&self, arguments: &[&str]) -> Result<GitCommand> {
        self.work_command(Verb::LsFiles, arguments)
    }

    /// The diff of the untracked file `path`, relative to the worktree's
    /// top, against nothing (`diff --no-index -- /dev/null <path>`), run in
    /// the worktree, where `--no-index` finds a relative path.
    pub fn untracked_diff(&self, path: &str, options: &[&str]) -> Result<GitCommand> {
        let relative = Path::new(path);
        if path.is_empty()
            || relative.is_absolute()
            || relative
                .components()
                .any(|component| !matches!(component, std::path::Component::Normal(_)))
        {
            return Err(Error::new(format!(
                "SeedDesk compares only a file below the worktree, not {path:?}"
            )));
        }
        let mut arguments = options.to_vec();
        arguments.extend(["--", "/dev/null", path]);
        let mut command = self.work_command(Verb::UntrackedDiff, &arguments)?;
        command.command_mut().current_dir(self.worktree_path());
        Ok(command)
    }

    /// git merge runs git stash create, which looks inside submodules from .gitmodules (and could
    /// run their config).
    /// Pass all worktree/index/HEAD .gitmodules names so each gets ignore = dirty.
    pub fn merge(
        &self,
        commit: &str,
        message: &str,
        options: &[&str],
        submodules: &[String],
    ) -> Result<GitCommand> {
        let message = format!("--message={message}");
        let mut arguments = options.to_vec();
        arguments.push(&message);
        arguments.push(commit);
        let settings = submodules
            .iter()
            .map(|name| (format!("submodule.{name}.ignore"), "dirty".to_owned()))
            .collect::<Vec<_>>();
        self.work_command_with(Verb::Merge, &settings, &arguments)
    }

    pub fn merge_abort(&self) -> Result<GitCommand> {
        self.work_command(Verb::MergeAbort, &[])
    }

    pub fn reset(&self, arguments: &[&str]) -> Result<GitCommand> {
        self.work_command(Verb::Reset, arguments)
    }

    pub fn checkout(&self, arguments: &[&str]) -> Result<GitCommand> {
        self.work_command(Verb::Checkout, arguments)
    }

    pub fn read_tree(&self, arguments: &[&str]) -> Result<GitCommand> {
        self.work_command(Verb::ReadTree, arguments)
    }

    pub fn clean(&self, arguments: &[&str]) -> Result<GitCommand> {
        self.work_command(Verb::Clean, arguments)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refused_options_and_positionals_are_refused_before_anything_runs() {
        assert!(Verb::Diff.check(&["--name-only", "-z", "--"]).is_ok());
        assert!(Verb::Diff
            .check(&["--no-renames", &"a".repeat(40), "--", "some/path"])
            .is_ok());
        assert!(Verb::Diff.check(&["main"]).is_err());
        assert!(Verb::Diff.check(&["--ext-diff"]).is_err());
        assert!(Verb::Diff.check(&["--ignore-submodules=none"]).is_err());
        assert!(Verb::Status.check(&["--recurse-submodules"]).is_err());
        assert!(Verb::LsFiles.check(&["-m"]).is_err());
        assert!(Verb::LsFiles.check(&["-om"]).is_err());
        assert!(Verb::LsFiles.check(&["--modified"]).is_err());
        assert!(Verb::LsFiles
            .check(&["--others", "--exclude-standard", "-z"])
            .is_ok());
        assert!(Verb::Merge.check(&["--autostash"]).is_err());
        assert!(Verb::Merge.check(&["-s", "ours"]).is_err());
        assert!(Verb::Merge.check(&["--strategy=ours"]).is_err());
        assert!(Verb::MergeAbort.check(&["--", "x"]).is_err());
        assert!(Verb::HeadRevParse
            .check(&["--verify", "HEAD^{commit}"])
            .is_ok());
        assert!(Verb::HeadRevParse.check(&["main"]).is_err());
        assert!(Verb::RevParse.check(&["--verify", "main^{commit}"]).is_ok());
        assert!(Verb::Log.check(&["--ext-diff"]).is_err());
        assert!(Verb::HashObject.check(&["-w", "--stdin"]).is_err());
        assert!(Verb::Config.check(&["--global", "user.name"]).is_err());
        assert!(Verb::CatFile.check(&["--filters", "HEAD:x"]).is_err());
    }

    #[test]
    fn the_lfs_filter_names_the_program_found() {
        let settings = lfs_filter_settings(Path::new("/usr/bin/git-lfs"));
        assert_eq!(
            settings,
            vec![
                (
                    "filter.lfs.process".to_owned(),
                    "'/usr/bin/git-lfs' filter-process".to_owned()
                ),
                (
                    "filter.lfs.clean".to_owned(),
                    "'/usr/bin/git-lfs' clean -- %f".to_owned()
                ),
                (
                    "filter.lfs.smudge".to_owned(),
                    "'/usr/bin/git-lfs' smudge -- %f".to_owned()
                ),
                ("filter.lfs.required".to_owned(), "false".to_owned()),
            ]
        );
    }
}
