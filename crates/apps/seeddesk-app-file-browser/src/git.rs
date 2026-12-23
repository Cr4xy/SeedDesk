//! What Git says about the folder the window shows: which repository it is
//! in, which branch is checked out, what is under way there, and what has
//! changed in each entry.
//!
//! Three things are read here, each the cheapest honest way:
//!
//! - **Where the repository is** ([`discover`]) is read straight from the
//!   disk: the nearest `.git` above the folder, a directory or the one-line
//!   file a linked worktree or a submodule keeps in its place. Nothing runs.
//! - **Which branch, and what is under way** ([`head`], [`operation`]) are a
//!   few small files in that repository's own directory, read the same way,
//!   so the branch is known before any program has started.
//! - **What has changed** ([`read_status`]) is Git's own answer. Ignore rules,
//!   the index, renames, submodules and conflicts are far too much to read
//!   again here and get right, so `git status` answers, in the shared tool
//!   sandbox ([`seeddesk_tool_sandbox`]) like every program this window
//!   starts merely because a folder is shown. It sees the work tree and the
//!   repository's directories read-only and nothing else of the machine — no
//!   home, no network — writes nothing, and takes no lock, so a Git command
//!   the person runs meanwhile is never told the index is busy.
//!
//! Git runs alone. A repository's own configuration, and a submodule's, can
//! name programs Git runs — filters, hooks, a file-system monitor — and a
//! folder somebody copied from elsewhere is a repository nobody vouches for,
//! while the marks need only its data settings. So Git never reads the
//! repository's own configuration file: it reads one File Explorer wrote
//! ([`written_configuration`]) at the place File Explorer names as the common
//! directory, holding only the settings of [`COPIED`] and [`COPIED_LISTS`] —
//! the repository format, file modes, line endings and the upstream — taken
//! from the repository's `config` and, when it asks for one, its
//! `config.worktree`. Settings outside that list (included files, a
//! repository-level excludes or attributes file, filters) do not affect the
//! marks, so they can differ from what `git status` says in a terminal.
//! Submodules are compared by their recorded commit only, so no Git starts
//! inside them: a submodule's uncommitted changes are marked inside its own
//! folder, not on its row in the parent. A repository that uses a Git
//! extension outside [`HANDLED_EXTENSIONS`] gets no reading at all, only the
//! reason.
//!
//! What it answers is gathered for the folder's own entries
//! ([`Status::marks`]): a file says how it differs, and a folder says the
//! most pressing thing about everything below it, so a change three folders
//! down still marks the folder that leads to it.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::Read;
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use seeddesk_tool_sandbox::{Resource, ToolSandbox};

/// Git, which every SeedDesk machine has: SeedDesk installs it, because every
/// build and launch reads the exact commit of its own checkout.
pub const GIT: &str = "/usr/bin/git";

/// How long one reading may take before it is given up. A repository large
/// enough to take longer shows its branch and no marks, which is true, rather
/// than marks that arrive after the person has moved on.
const PATIENCE: Duration = Duration::from_secs(20);

/// The most Git may say about one folder. Past this the folder holds more
/// changed and ignored names than anybody reads badges for, and the reading
/// is given up rather than held in memory.
const MOST_OUTPUT: usize = 32 * 1024 * 1024;

/// Private scratch for Git. Status writes nothing, so this is only room to
/// spare.
const SCRATCH_BYTES: u64 = 16 * 1024 * 1024;

/// What Git is held to. The address space leaves room for a large
/// repository's index and maps; how much packed history Git maps at once is
/// bounded in its settings.
const LIMITS: [(Resource, u64); 4] = [
    (Resource::AddressSpace, 4 * 1024 * 1024 * 1024),
    (Resource::Cpu, 60),
    (Resource::FileSize, SCRATCH_BYTES),
    (Resource::CoreDump, 0),
];

/// The largest `.git` file worth reading as a pointer to a repository: one
/// line naming a directory.
const MOST_POINTER: u64 = 4096;

const MOST_CONFIG: u64 = 1024 * 1024;

/// Only safe data keys may be listed here: never add keys that can name programs, hooks, filters,
/// includes, or paths.
const COPIED: [&str; 21] = [
    "core.repositoryformatversion",
    "core.bare",
    "core.filemode",
    "core.symlinks",
    "core.ignorecase",
    "core.precomposeunicode",
    "core.autocrlf",
    "core.eol",
    "core.safecrlf",
    "core.checkstat",
    "core.trustctime",
    "core.sparsecheckout",
    "core.sparsecheckoutcone",
    "index.sparse",
    "extensions.objectformat",
    "extensions.refstorage",
    "extensions.preciousobjects",
    "extensions.partialclone",
    "extensions.relativeworktrees",
    "status.showuntrackedfiles",
    "status.aheadbehind",
];

/// (section, key, collect_all): true keeps all values, false keeps only the last.
const COPIED_LISTS: [(&str, &str, bool); 3] = [
    ("branch", "remote", false),
    ("branch", "merge", true),
    ("remote", "fetch", true),
];

/// Five extensions are copied verbatim, while `worktreeConfig` merges `config.worktree` into the
/// generated config; any other `extensions.*` key skips reading.
const HANDLED_EXTENSIONS: [&str; 6] = [
    "objectformat",
    "refstorage",
    "preciousobjects",
    "partialclone",
    "relativeworktrees",
    "worktreeconfig",
];

/// The address every copied remote is given. A reading never contacts a
/// remote; with an address Git takes the remote as configured and reads
/// nothing else to find one.
const NO_REMOTE: &[u8] = b"/nonexistent";

const WORK: &str = "/repo/work";
const GIT_DIRECTORY: &str = "/repo/git";
const COMMON: &str = "/repo/common";

/// One repository with a work tree: where its files are, where its own
/// directory is, and where the directory its worktrees share is — the same
/// one, unless this is a linked worktree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Repository {
    pub work_tree: PathBuf,
    pub git_dir: PathBuf,
    pub common_dir: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Head {
    /// A branch, by its short name, whether or not it has a commit yet.
    Branch(String),
    /// No branch: the first seven characters of the commit.
    Detached(String),
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Operation {
    Merging,
    Rebasing { step: Option<(u32, u32)> },
    CherryPicking,
    Reverting,
    Bisecting,
}

/// Ordered least-to-most urgent so derived Ord picks the highest-priority mark.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Mark {
    Ignored,
    /// Git does not track it yet.
    New,
    /// Its changes are staged for the next commit, and nothing else changed.
    Staged,
    Changed,
    Conflicted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Marked {
    pub mark: Mark,
    /// Whether the mark is about something inside this folder rather than
    /// about the folder itself, as a folder Git does not track at all is.
    pub inside: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    /// Each entry of the folder that Git has something to say about, by its
    /// name. An entry without one is exactly as the last commit has it.
    pub marks: BTreeMap<OsString, Marked>,
    /// What Git says about the whole of the folder, when it says one thing
    /// of it: ignored, or not tracked at all. Git then names none of its
    /// entries.
    pub whole: Option<Mark>,
    pub branch: Option<String>,
    pub changed: usize,
    pub staged: usize,
    pub new: usize,
    pub conflicted: usize,
    /// Files that are gone from the work tree or the index. They have no row
    /// to mark, so they are only counted.
    pub deleted: usize,
    pub upstream: Option<Upstream>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Upstream {
    pub name: String,
    pub ahead: u32,
    pub behind: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unread {
    Superseded,
    /// Git did not answer within [`PATIENCE`], or said more than
    /// [`MOST_OUTPUT`].
    TooLarge,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reading {
    pub work_tree: PathBuf,
    pub head: Head,
    pub operation: Option<Operation>,
    /// `None` while Git is still being asked, and when it could not answer.
    pub status: Option<Status>,
    /// Whether Git was asked and could not answer.
    pub unread: bool,
    /// The Git extension, by its full lowercased name, that keeps Git from
    /// being asked about this repository at all ([`HANDLED_EXTENSIONS`]).
    pub unknown_extension: Option<String>,
}

/// Walks ancestors of canonicalized `directory` for `.git` without starting Git; returns `None`
/// inside `.git`, for bare repos, or if config relocates the work tree.
pub fn discover(directory: &Path) -> Option<Repository> {
    let directory = std::fs::canonicalize(directory).ok()?;
    let (folder, git_dir) = directory
        .ancestors()
        .find_map(|folder| Some((folder, git_directory_of(folder)?)))?;
    if directory.starts_with(&git_dir) {
        return None;
    }
    let common_dir = match small_file(&git_dir.join("commondir"), MOST_POINTER) {
        Some(bytes) => {
            let named = PathBuf::from(OsString::from_vec(bytes.trim_ascii().to_vec()));
            std::fs::canonicalize(git_dir.join(named)).ok()?
        }
        None => git_dir.clone(),
    };
    // What is handed to the sandbox is a repository's directory, whatever
    // the file that named it says.
    if !(common_dir.join("objects").is_dir() && common_dir.join("refs").is_dir()) {
        return None;
    }
    if common_dir == git_dir {
        let config =
            settings(&small_file(&git_dir.join("config"), MOST_CONFIG).unwrap_or_default());
        if last_value(&config, "core", "bare")
            .is_some_and(|bare| truth(bare.as_deref()) == Some(true))
        {
            return None;
        }
        if let Some(elsewhere) = last_value(&config, "core", "worktree")
            .flatten()
            .filter(|elsewhere| !elsewhere.is_empty())
        {
            if std::fs::canonicalize(git_dir.join(OsStr::from_bytes(&elsewhere))).ok()? != folder {
                return None;
            }
        }
    }
    Some(Repository {
        work_tree: folder.to_owned(),
        git_dir,
        common_dir,
    })
}

fn git_directory_of(folder: &Path) -> Option<PathBuf> {
    let dot = folder.join(".git");
    let found = if std::fs::metadata(&dot).ok()?.is_dir() {
        dot
    } else {
        let bytes = small_file(&dot, MOST_POINTER)?;
        let named = bytes.trim_ascii().strip_prefix(b"gitdir:")?.trim_ascii();
        folder.join(OsStr::from_bytes(named))
    };
    let found = std::fs::canonicalize(found).ok()?;
    found.join("HEAD").is_file().then_some(found)
}

fn on_local_storage(paths: &[&Path]) -> bool {
    crate::filesystem_scope::MountTable::read().is_ok_and(|table| {
        paths.iter().all(|path| {
            table
                .mount_for(path)
                .is_some_and(|mount| mount.local_files())
        })
    })
}

/// A small ordinary file, read whole. Anything else in its place, a pipe
/// nobody writes to or a file without an end, is not read and never waited
/// for.
fn small_file(path: &Path, most: u64) -> Option<Vec<u8>> {
    use rustix::fs::{FileType, Mode, OFlags};
    let file = rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .ok()?;
    let kind = FileType::from_raw_mode(rustix::fs::fstat(&file).ok()?.st_mode);
    if !kind.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    File::from(file)
        .take(most + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= most).then_some(bytes)
}

/// The repository's configuration file at `path`, read whole: `None` when
/// there is none. Anything but a small regular file in its place, a link
/// among them, is an error, so the file is never read through a link.
fn configuration_file(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    use rustix::fs::{FileType, Mode, OFlags};
    let file = match rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(file) => file,
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if !FileType::from_raw_mode(rustix::fs::fstat(&file)?.st_mode).is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "a repository's configuration is not a regular file",
        ));
    }
    let mut bytes = Vec::new();
    File::from(file)
        .take(MOST_CONFIG + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MOST_CONFIG {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "a repository's configuration is too large",
        ));
    }
    Ok(Some(bytes))
}

fn line_of(path: &Path) -> Option<String> {
    let bytes = small_file(path, MOST_POINTER)?;
    let line = bytes.split(|byte| *byte == b'\n').next()?;
    Some(String::from_utf8_lossy(line.trim_ascii()).into_owned())
}

pub fn head(repository: &Repository) -> Head {
    let Some(line) = line_of(&repository.git_dir.join("HEAD")) else {
        return Head::Unknown;
    };
    head_of(&line)
}

fn head_of(line: &str) -> Head {
    if let Some(reference) = line.strip_prefix("ref:") {
        let reference = reference.trim();
        return match reference.strip_prefix("refs/heads/") {
            // Reftable repos write ref: refs/heads/.invalid in HEAD; Git status reports the branch.
            Some("" | ".invalid") | None => Head::Unknown,
            Some(branch) => Head::Branch(branch.to_owned()),
        };
    }
    let commit = line.trim();
    if commit.len() >= 40 && commit.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Head::Detached(commit[..7].to_owned())
    } else {
        Head::Unknown
    }
}

pub fn operation(repository: &Repository) -> Option<Operation> {
    let git = &repository.git_dir;
    let number = |path: PathBuf| line_of(&path)?.parse::<u32>().ok();
    for (directory, done, all) in [
        ("rebase-merge", "msgnum", "end"),
        ("rebase-apply", "next", "last"),
    ] {
        let directory = git.join(directory);
        if directory.is_dir() {
            let step = number(directory.join(done)).zip(number(directory.join(all)));
            return Some(Operation::Rebasing {
                step: step.filter(|(done, all)| *all > 0 && done <= all),
            });
        }
    }
    [
        ("MERGE_HEAD", Operation::Merging),
        ("CHERRY_PICK_HEAD", Operation::CherryPicking),
        ("REVERT_HEAD", Operation::Reverting),
        ("BISECT_LOG", Operation::Bisecting),
    ]
    .into_iter()
    .find(|(name, _)| git.join(name).is_file())
    .map(|(_, operation)| operation)
}

/// During a rebase `HEAD` names no branch; the branch being rebased is the
/// one the person is on, as far as they are concerned.
pub fn rebased_branch(repository: &Repository) -> Option<String> {
    ["rebase-merge", "rebase-apply"]
        .into_iter()
        .find_map(|directory| {
            let line = line_of(&repository.git_dir.join(directory).join("head-name"))?;
            line.strip_prefix("refs/heads/").map(str::to_owned)
        })
}

/// Reads repository location, branch, and in-progress op from disk; returns `None` outside a repo
/// or on network/FUSE mounts where Git's many file reads would stall.
pub fn found(directory: &Path) -> Option<(Repository, Reading)> {
    // Recheck after discover because a .git file can point onto non-local storage.
    let really = std::fs::canonicalize(directory).ok()?;
    if !on_local_storage(&[&really]) {
        return None;
    }
    let repository = discover(&really)?;
    if !on_local_storage(&[
        &repository.work_tree,
        &repository.git_dir,
        &repository.common_dir,
    ]) {
        return None;
    }
    // A repository using an extension no reading handles is asked nothing,
    // and nothing else of its directory is read.
    let unknown = configuration_file(&repository.common_dir.join("config"))
        .ok()
        .flatten()
        .and_then(|config| unknown_extension(&settings(&config)));
    if let Some(extension) = unknown {
        let reading = Reading {
            work_tree: repository.work_tree.clone(),
            head: Head::Unknown,
            operation: None,
            status: None,
            unread: false,
            unknown_extension: Some(extension),
        };
        return Some((repository, reading));
    }
    let operation = operation(&repository);
    let head = match (head(&repository), &operation) {
        (Head::Detached(commit), Some(Operation::Rebasing { .. })) => rebased_branch(&repository)
            .map(Head::Branch)
            .unwrap_or(Head::Detached(commit)),
        (head, _) => head,
    };
    let reading = Reading {
        work_tree: repository.work_tree.clone(),
        head,
        operation,
        status: None,
        unread: false,
        unknown_extension: None,
    };
    Some((repository, reading))
}

/// Paths whose changes invalidate a reading (repo dirs for HEAD/index/ops and the branch ref); the
/// `bool` is `true` for directories to watch and `false` for files.
pub fn followed(repository: &Repository, reading: &Reading) -> Vec<(PathBuf, bool)> {
    let mut followed = vec![(repository.git_dir.clone(), true)];
    if repository.common_dir != repository.git_dir {
        followed.push((repository.common_dir.clone(), true));
    }
    if let Head::Branch(branch) = &reading.head {
        followed.push((repository.common_dir.join("refs/heads").join(branch), false));
    }
    // A repository may keep every ref, its upstream's included, in tables
    // instead; a linked work tree then has tables of its own beside them.
    for directory in [&repository.common_dir, &repository.git_dir] {
        let tables = directory.join("reftable");
        if tables.is_dir() && !followed.iter().any(|(path, _)| *path == tables) {
            followed.push((tables, true));
        }
    }
    followed
}

/// The ref of the branch's upstream, once Git has named it: a push or a
/// fetch moves it, and with it how far apart the two are.
pub fn followed_upstream(repository: &Repository, reading: &Reading) -> Option<PathBuf> {
    let upstream = reading.status.as_ref()?.upstream.as_ref()?;
    Some(
        repository
            .common_dir
            .join("refs/remotes")
            .join(&upstream.name),
    )
}

/// Ask Git what changed in `directory`, inside `repository`, giving up when
/// `stop` becomes readable (a newer question) or [`PATIENCE`] passes.
pub fn read_status(
    repository: &Repository,
    directory: &Path,
    stop: BorrowedFd<'_>,
) -> Result<Status, Unread> {
    let excludes = global_excludes().and_then(|path| File::open(path).ok());
    let deadline = Instant::now() + PATIENCE;
    let bound = || deadline.checked_duration_since(Instant::now());
    status_with(repository, directory, stop, excludes.as_ref(), &bound)
}

/// [`read_status`] with `excludes`, the person's own ignore file, if any,
/// waiting for Git as long as `bound` allows.
fn status_with(
    repository: &Repository,
    directory: &Path,
    stop: BorrowedFd<'_>,
    excludes: Option<&File>,
    bound: &impl crate::wait::Bound,
) -> Result<Status, Unread> {
    let prefix = prefix_of(repository, directory).ok_or(Unread::Failed)?;
    let command = status_command(repository, &prefix, excludes).map_err(|error| {
        eprintln!("file-explorer: cannot ask Git about this folder: {error}");
        Unread::Failed
    })?;
    let output = run(command, stop, bound)?;
    Ok(parse(&output, &prefix))
}

fn prefix_of(repository: &Repository, directory: &Path) -> Option<Vec<u8>> {
    let inside = std::fs::canonicalize(directory).ok()?;
    let relative = inside.strip_prefix(&repository.work_tree).ok()?;
    Some(relative.as_os_str().as_bytes().to_vec())
}

fn status_command(
    repository: &Repository,
    prefix: &[u8],
    excludes: Option<&File>,
) -> std::io::Result<Command> {
    let configuration = configuration_for(repository)?;
    let directory = |path: &Path| {
        rustix::fs::open(
            path,
            rustix::fs::OFlags::RDONLY
                | rustix::fs::OFlags::DIRECTORY
                | rustix::fs::OFlags::CLOEXEC,
            rustix::fs::Mode::empty(),
        )
        .map_err(std::io::Error::from)
    };
    let mut sandbox = ToolSandbox::new(GIT);
    let work = directory(&repository.work_tree)?;
    sandbox.read_only_directory(&work, WORK)?;
    // The repository's directories are shown where the work tree already
    // shows them when they lie inside it, and in a place of their own when
    // they lie elsewhere, as a linked worktree's do.
    let place = |path: &Path, mounts: &[(&Path, &str)]| -> Option<PathBuf> {
        mounts.iter().find_map(|(host, inside)| {
            path.strip_prefix(host)
                .ok()
                .map(|below| Path::new(inside).join(below))
        })
    };
    let mut mounts: Vec<(&Path, &str)> = vec![(repository.work_tree.as_path(), WORK)];
    let mut held = Vec::new();
    for (path, inside) in [
        (&repository.common_dir, COMMON),
        (&repository.git_dir, GIT_DIRECTORY),
    ] {
        if place(path, &mounts).is_none() {
            let opened = directory(path)?;
            sandbox.read_only_directory(&opened, inside)?;
            held.push(opened);
            mounts.push((path.as_path(), inside));
        }
    }
    let git_dir = place(&repository.git_dir, &mounts).expect("the repository is shown");
    let common_dir = place(&repository.common_dir, &mounts).expect("the repository is shown");
    // The only repository configuration Git reads, in place of the
    // repository's own file at the common directory File Explorer names.
    sandbox.read_only_data(&configuration, common_dir.join("config"))?;
    sandbox
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .env("GIT_DIR", &git_dir)
        .env("GIT_WORK_TREE", WORK)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        // Always set GIT_COMMON_DIR so a commondir file cannot redirect Git to another config or
        // repo.
        .env("GIT_COMMON_DIR", &common_dir);
    sandbox.args(["-C", WORK]);
    // Disable fsmonitor so Git does not wait for a session daemon absent from the sandbox.
    sandbox.args([
        "-c",
        "core.fsmonitor=false",
        "-c",
        "core.packedGitWindowSize=32m",
        "-c",
        "core.packedGitLimit=256m",
    ]);
    if let Some(excludes) = excludes {
        let inside = sandbox.input(excludes, "excludes")?;
        let mut setting = OsString::from("core.excludesFile=");
        setting.push(inside);
        sandbox.arg("-c").arg(setting);
    }
    sandbox.args([
        "--no-optional-locks",
        "status",
        "--porcelain=v2",
        "-z",
        "--branch",
        "--ignored=matching",
        // CLI flag overrides .gitmodules so Git checks submodule commit only without entering it.
        "--ignore-submodules=dirty",
    ]);
    if !prefix.is_empty() {
        // Literal, from the top: a folder called `*` is that folder.
        let mut pathspec = OsString::from(":(top,literal)");
        pathspec.push(OsStr::from_bytes(prefix));
        sandbox.arg("--").arg(pathspec);
    }
    sandbox.scratch_limit(SCRATCH_BYTES);
    for (resource, maximum) in LIMITS {
        sandbox.limit(resource, maximum);
    }
    let command = sandbox.command();
    drop(held);
    drop(work);
    command
}

fn run(
    mut command: Command,
    stop: BorrowedFd<'_>,
    bound: &impl crate::wait::Bound,
) -> Result<Vec<u8>, Unread> {
    // A question superseded before Git started is not asked at all.
    let asked_again = crate::wait::first_ready(
        &[(stop, crate::wait::Interest::Readable)],
        &crate::wait::Now,
    );
    if matches!(asked_again, Ok(Some(_))) {
        return Err(Unread::Superseded);
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| Unread::Failed)?;
    drop(command);
    let running = crate::child::ReapChild(&mut child);
    let mut answer = running.0.stdout.take().ok_or(Unread::Failed)?;
    {
        use rustix::fs::{fcntl_getfl, fcntl_setfl, OFlags};
        let flags = fcntl_getfl(&answer).map_err(|_| Unread::Failed)?;
        fcntl_setfl(&answer, flags | OFlags::NONBLOCK).map_err(|_| Unread::Failed)?;
    }
    let mut output = Vec::new();
    let mut chunk = [0_u8; 64 * 1024];
    loop {
        match answer.read(&mut chunk) {
            Ok(0) => break,
            Ok(count) if output.len() + count > MOST_OUTPUT => return Err(Unread::TooLarge),
            Ok(count) => output.extend_from_slice(&chunk[..count]),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                let ready = crate::wait::first_ready(
                    &[
                        (stop, crate::wait::Interest::Readable),
                        (answer.as_fd(), crate::wait::Interest::Readable),
                    ],
                    bound,
                )
                .map_err(|_| Unread::Failed)?;
                match ready {
                    Some(0) => return Err(Unread::Superseded),
                    Some(_) => {}
                    None => return Err(Unread::TooLarge),
                }
            }
            Err(_) => return Err(Unread::Failed),
        }
    }
    match crate::wait::child_exit(running.0, bound) {
        Ok(Some(status)) if status.success() => Ok(output),
        Ok(None) => Err(Unread::TooLarge),
        _ => Err(Unread::Failed),
    }
}

/// Resolves `core.excludesFile` (or Git's default under `$HOME`) because the sandbox hides home, so
/// only this file is handed in.
fn global_excludes() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())?;
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|config| config.is_absolute())
        .unwrap_or_else(|| home.join(".config"));
    let named = [config.join("git/config"), home.join(".gitconfig")]
        .iter()
        .filter_map(|path| std::fs::read(path).ok())
        .filter_map(|text| {
            last_value(&settings(&text), "core", "excludesfile")
                .flatten()
                .filter(|named| !named.is_empty())
        })
        // Git reads ~/.gitconfig after its XDG file, so the later one wins.
        .next_back()
        .map(|named| match named.strip_prefix(b"~/") {
            Some(below) => home.join(OsStr::from_bytes(below)),
            None => PathBuf::from(OsString::from_vec(named)),
        });
    named
        .filter(|path| path.is_absolute())
        .or_else(|| Some(config.join("git/ignore")))
        .filter(|path| path.is_file())
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Setting {
    /// The section's name, lowercased.
    section: String,
    /// The subsection, as `[section "subsection"]` writes it, or lowercased
    /// from the older `[section.subsection]`, as Git reads that form.
    subsection: Option<Vec<u8>>,
    /// The key, lowercased.
    key: String,
    /// The value; `None` for a key written without `=`, which Git reads as
    /// true.
    value: Option<Vec<u8>>,
}

impl Setting {
    fn is(&self, section: &str, key: &str) -> bool {
        self.subsection.is_none() && self.section == section && self.key == key
    }
}

/// Parses Git config syntax in order, skipping unrecognized lines and any keys after an
/// unrecognized section header. Includes (`[include]`, `[includeIf]`) are intentionally never
/// followed.
fn settings(text: &[u8]) -> Vec<Setting> {
    // Git reads a line ending in a carriage return as ending without it.
    let mut normal = Vec::with_capacity(text.len());
    let mut bytes = text.iter().copied().peekable();
    while let Some(byte) = bytes.next() {
        if !(byte == b'\r' && bytes.peek() == Some(&b'\n')) {
            normal.push(byte);
        }
    }
    let mut cursor = Cursor {
        bytes: &normal,
        at: 0,
    };
    let mut section: Option<(String, Option<Vec<u8>>)> = None;
    let mut found = Vec::new();
    loop {
        while cursor.peek().is_some_and(|byte| byte.is_ascii_whitespace()) {
            cursor.at += 1;
        }
        let Some(first) = cursor.peek() else {
            break;
        };
        let line = cursor.at;
        let understood = match first {
            b'#' | b';' => false,
            b'[' => {
                cursor.at += 1;
                section = section_header(&mut cursor);
                section.is_some()
            }
            first if first.is_ascii_alphabetic() => match setting_line(&mut cursor) {
                Some((key, value)) => {
                    if let Some((name, subsection)) = &section {
                        found.push(Setting {
                            section: name.clone(),
                            subsection: subsection.clone(),
                            key,
                            value,
                        });
                    }
                    true
                }
                None => false,
            },
            _ => false,
        };
        if !understood {
            cursor.at = line;
            cursor.skip_line();
        }
    }
    found
}

struct Cursor<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Cursor<'_> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.at).copied()
    }

    fn next(&mut self) -> Option<u8> {
        let byte = self.peek()?;
        self.at += 1;
        Some(byte)
    }

    fn skip_line(&mut self) {
        while let Some(byte) = self.next() {
            if byte == b'\n' {
                break;
            }
        }
    }
}

/// The section a header names, read after its `[`.
fn section_header(cursor: &mut Cursor<'_>) -> Option<(String, Option<Vec<u8>>)> {
    let mut name = String::new();
    loop {
        match cursor.next()? {
            b']' => {
                if name.is_empty() {
                    return None;
                }
                let name = name.to_ascii_lowercase();
                // The older form, which Git lowercases whole.
                return Some(match name.split_once('.') {
                    Some(("", _)) => return None,
                    Some((section, subsection)) => {
                        (section.to_owned(), Some(subsection.as_bytes().to_vec()))
                    }
                    None => (name, None),
                });
            }
            b' ' | b'\t' => {
                while matches!(cursor.peek(), Some(b' ' | b'\t')) {
                    cursor.at += 1;
                }
                if name.is_empty() || cursor.next()? != b'"' {
                    return None;
                }
                let mut subsection = Vec::new();
                loop {
                    match cursor.next()? {
                        b'\n' => return None,
                        b'"' => break,
                        b'\\' => match cursor.next()? {
                            b'\n' => return None,
                            escaped => subsection.push(escaped),
                        },
                        byte => subsection.push(byte),
                    }
                }
                if cursor.next()? != b']' {
                    return None;
                }
                return Some((name.to_ascii_lowercase(), Some(subsection)));
            }
            byte if byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'.' => {
                name.push(char::from(byte));
            }
            _ => return None,
        }
    }
}

fn setting_line(cursor: &mut Cursor<'_>) -> Option<(String, Option<Vec<u8>>)> {
    let mut key = String::new();
    while let Some(byte) = cursor
        .peek()
        .filter(|byte| byte.is_ascii_alphanumeric() || *byte == b'-')
    {
        key.push(char::from(byte.to_ascii_lowercase()));
        cursor.at += 1;
    }
    while matches!(cursor.peek(), Some(b' ' | b'\t')) {
        cursor.at += 1;
    }
    match cursor.next() {
        None | Some(b'\n') => Some((key, None)),
        Some(b'=') => Some((key, Some(setting_value(cursor)?))),
        Some(_) => None,
    }
}

/// A value, read after its `=` to past the end of its line, as Git reads
/// one: spaces around it dropped, runs of spaces inside it kept, quotes
/// removed and escapes resolved.
fn setting_value(cursor: &mut Cursor<'_>) -> Option<Vec<u8>> {
    let mut value = Vec::new();
    let (mut quoted, mut comment, mut spaces) = (false, false, 0);
    loop {
        let Some(byte) = cursor.next() else {
            return (!quoted).then_some(value);
        };
        if byte == b'\n' {
            return (!quoted).then_some(value);
        }
        if comment {
            continue;
        }
        if !quoted {
            if byte == b'#' || byte == b';' {
                comment = true;
                continue;
            }
            if byte.is_ascii_whitespace() {
                if !value.is_empty() {
                    spaces += 1;
                }
                continue;
            }
        }
        value.extend(std::iter::repeat_n(b' ', spaces));
        spaces = 0;
        match byte {
            b'\\' => match cursor.next()? {
                b'\n' => {}
                b't' => value.push(b'\t'),
                b'b' => value.push(0x08),
                b'n' => value.push(b'\n'),
                escaped @ (b'\\' | b'"') => value.push(escaped),
                _ => return None,
            },
            b'"' => quoted = !quoted,
            byte => value.push(byte),
        }
    }
}

fn last_value(settings: &[Setting], section: &str, key: &str) -> Option<Option<Vec<u8>>> {
    settings
        .iter()
        .rev()
        .find(|setting| setting.is(section, key))
        .map(|setting| setting.value.clone())
}

fn truth(value: Option<&[u8]>) -> Option<bool> {
    let Some(value) = value else {
        return Some(true);
    };
    let text = std::str::from_utf8(value).ok()?;
    let lower = text.to_ascii_lowercase();
    match lower.as_str() {
        "" | "false" | "no" | "off" => Some(false),
        "true" | "yes" | "on" => Some(true),
        _ => {
            let number = lower.strip_suffix(['k', 'm', 'g']).unwrap_or(&lower);
            number.parse::<i64>().ok().map(|number| number != 0)
        }
    }
}

/// Returns the first unhandled `extensions.*` key sanitized for display: lowercased, at most 40
/// characters from `[a-z0-9-.]`, or `"extensions"` otherwise.
fn unknown_extension(settings: &[Setting]) -> Option<String> {
    let setting = settings.iter().find(|setting| {
        setting.section == "extensions"
            && !(setting.subsection.is_none() && HANDLED_EXTENSIONS.contains(&setting.key.as_str()))
    })?;
    let mut name = String::from("extensions.");
    if let Some(subsection) = &setting.subsection {
        name.push_str(&String::from_utf8_lossy(subsection));
        name.push('.');
    }
    name.push_str(&setting.key);
    let name: String = name.to_lowercase().chars().take(40).collect();
    Some(
        if name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
        {
            name
        } else {
            "extensions".to_owned()
        },
    )
}

/// Builds the config File Explorer writes from `config` (and `config.worktree` if enabled); errors
/// if `config` is missing, a symlink, non-regular, oversized, or uses an unhandled extension.
fn configuration_for(repository: &Repository) -> std::io::Result<Vec<u8>> {
    let common = configuration_file(&repository.common_dir.join("config"))?.ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "the repository has no configuration",
        )
    })?;
    let common = settings(&common);
    if let Some(extension) = unknown_extension(&common) {
        return Err(std::io::Error::other(format!(
            "the repository uses {extension}, which is not read"
        )));
    }
    let worktree = if asks_for_worktree_configuration(&common) {
        configuration_file(&repository.git_dir.join("config.worktree"))?.map(|text| settings(&text))
    } else {
        None
    };
    Ok(written_configuration(&common, worktree.as_deref()))
}

/// Git ignores all extensions (including worktreeConfig) unless core.repositoryformatversion is
/// set.
fn asks_for_worktree_configuration(common: &[Setting]) -> bool {
    common
        .iter()
        .any(|setting| setting.is("core", "repositoryformatversion"))
        && last_value(common, "extensions", "worktreeconfig")
            .is_some_and(|value| truth(value.as_deref()) == Some(true))
}

type Copied = (String, Option<Vec<u8>>, String, Vec<Vec<u8>>);

/// Emits only `COPIED`/`COPIED_LISTS` keys with quoted values and `NO_REMOTE` for remotes so a
/// misparse can never name a program. Appends `worktree` after `common`, dropping its format
/// version and extensions as Git does.
fn written_configuration(common: &[Setting], worktree: Option<&[Setting]>) -> Vec<u8> {
    let mut kept: Vec<Copied> = Vec::new();
    let from_worktree = worktree.into_iter().flatten().filter(|setting| {
        setting.section != "extensions" && !setting.is("core", "repositoryformatversion")
    });
    for setting in common.iter().chain(from_worktree) {
        let list = match &setting.subsection {
            None => {
                let name = format!("{}.{}", setting.section, setting.key);
                if !COPIED.contains(&name.as_str()) {
                    continue;
                }
                false
            }
            Some(_) => match COPIED_LISTS
                .iter()
                .find(|(section, key, _)| *section == setting.section && *key == setting.key)
            {
                Some((_, _, list)) => *list,
                None => continue,
            },
        };
        let value = setting.value.clone().unwrap_or_else(|| b"true".to_vec());
        let place = kept.iter().position(|(section, subsection, key, _)| {
            *section == setting.section && *subsection == setting.subsection && *key == setting.key
        });
        let unwritable = |bytes: &[u8]| bytes.contains(&b'\n') || bytes.contains(&0);
        if unwritable(&value) || setting.subsection.as_deref().is_some_and(unwritable) {
            // Dropped: a single value goes whole rather than leave an
            // earlier one in its place.
            if let (Some(place), false) = (place, list) {
                kept.remove(place);
            }
            continue;
        }
        match place {
            Some(place) if list => kept[place].3.push(value),
            Some(place) => kept[place].3 = vec![value],
            None => kept.push((
                setting.section.clone(),
                setting.subsection.clone(),
                setting.key.clone(),
                vec![value],
            )),
        }
    }
    let mut remotes: Vec<Vec<u8>> = kept
        .iter()
        .filter(|(section, _, key, _)| section == "remote" && key == "fetch")
        .filter_map(|(_, subsection, _, _)| subsection.clone())
        .collect();
    remotes.extend(
        kept.iter()
            .find(|(section, subsection, key, _)| {
                section == "extensions" && subsection.is_none() && key == "partialclone"
            })
            .and_then(|(_, _, _, values)| values.last().cloned()),
    );
    for remote in remotes {
        if !kept.iter().any(|(section, subsection, key, _)| {
            section == "remote" && subsection.as_ref() == Some(&remote) && key == "url"
        }) {
            kept.push((
                "remote".to_owned(),
                Some(remote),
                "url".to_owned(),
                vec![NO_REMOTE.to_vec()],
            ));
        }
    }
    let quoted = |bytes: &[u8], text: &mut Vec<u8>| {
        text.push(b'"');
        for &byte in bytes {
            if byte == b'\\' || byte == b'"' {
                text.push(b'\\');
            }
            text.push(byte);
        }
        text.push(b'"');
    };
    let mut text = Vec::new();
    let mut groups: Vec<(&str, Option<&[u8]>)> = Vec::new();
    for (section, subsection, _, _) in &kept {
        if !groups.contains(&(section.as_str(), subsection.as_deref())) {
            groups.push((section.as_str(), subsection.as_deref()));
        }
    }
    for (section, subsection) in groups {
        text.push(b'[');
        text.extend_from_slice(section.as_bytes());
        if let Some(subsection) = subsection {
            text.push(b' ');
            quoted(subsection, &mut text);
        }
        text.extend_from_slice(b"]\n");
        for (_, _, key, values) in kept
            .iter()
            .filter(|(s, sub, _, _)| s == section && sub.as_deref() == subsection)
        {
            for value in values {
                text.push(b'\t');
                text.extend_from_slice(key.as_bytes());
                text.extend_from_slice(b" = ");
                quoted(value, &mut text);
                text.push(b'\n');
            }
        }
    }
    text
}

/// What `git status --porcelain=v2 -z --branch` said, gathered for the
/// entries of the folder at `prefix`.
pub fn parse(output: &[u8], prefix: &[u8]) -> Status {
    let mut status = Status::default();
    let mut upstream: Option<String> = None;
    let mut ahead_behind: Option<(u32, u32)> = None;
    let mut records = output.split(|byte| *byte == 0);
    while let Some(record) = records.next() {
        let Some((&kind, rest)) = record.split_first() else {
            continue;
        };
        let rest = rest.strip_prefix(b" ").unwrap_or(rest);
        let (mark, deleted, path) = match kind {
            b'#' => {
                header(rest, &mut status.branch, &mut upstream, &mut ahead_behind);
                continue;
            }
            b'1' => {
                let Some((xy, path)) = fields(rest, 7) else {
                    continue;
                };
                (changed_mark(xy), is_deleted(xy), path)
            }
            b'2' => {
                // A rename carries where it came from as the next record.
                let _from = records.next();
                let Some((xy, path)) = fields(rest, 8) else {
                    continue;
                };
                (changed_mark(xy), is_deleted(xy), path)
            }
            b'u' => {
                let Some((_, path)) = fields(rest, 9) else {
                    continue;
                };
                (Some(Mark::Conflicted), false, path)
            }
            b'?' => (Some(Mark::New), false, rest),
            b'!' => (Some(Mark::Ignored), false, rest),
            _ => continue,
        };
        let Some(mark) = mark else {
            continue;
        };
        if let Some(folder) = path.strip_suffix(b"/") {
            if !prefix.is_empty() && (folder == prefix || below_prefix(prefix, folder).is_some()) {
                status.whole = Some(mark);
                continue;
            }
        }
        let Some(below) = below_prefix(path, prefix) else {
            continue;
        };
        let (child, inside) = match below.iter().position(|byte| *byte == b'/') {
            // `name/` is how Git names a whole folder it says one thing of.
            Some(slash) => (&below[..slash], slash + 1 < below.len()),
            None => (below, false),
        };
        if child.is_empty() {
            continue;
        }
        if mark == Mark::Ignored {
            if !inside {
                status
                    .marks
                    .entry(OsStr::from_bytes(child).to_owned())
                    .or_insert(Marked {
                        mark,
                        inside: false,
                    });
            }
            continue;
        }
        if deleted {
            status.deleted += 1;
        } else {
            let counted = match mark {
                Mark::Conflicted => &mut status.conflicted,
                Mark::Changed => &mut status.changed,
                Mark::Staged => &mut status.staged,
                Mark::New | Mark::Ignored => &mut status.new,
            };
            *counted += 1;
        }
        // A deleted file has no row of its own; the folder it was in has.
        if deleted && !inside {
            continue;
        }
        let entry = status
            .marks
            .entry(OsStr::from_bytes(child).to_owned())
            .or_insert(Marked {
                mark: Mark::Ignored,
                inside,
            });
        if mark > entry.mark {
            *entry = Marked { mark, inside };
        }
    }
    status.upstream = upstream.map(|name| {
        let (ahead, behind) = ahead_behind.unwrap_or_default();
        Upstream {
            name,
            ahead,
            behind,
        }
    });
    status
}

fn header(
    rest: &[u8],
    branch: &mut Option<String>,
    upstream: &mut Option<String>,
    ahead_behind: &mut Option<(u32, u32)>,
) {
    let text = String::from_utf8_lossy(rest);
    if let Some(name) = text.strip_prefix("branch.head ") {
        *branch = (name != "(detached)").then(|| name.to_owned());
    } else if let Some(name) = text.strip_prefix("branch.upstream ") {
        *upstream = Some(name.trim().to_owned());
    } else if let Some(counts) = text.strip_prefix("branch.ab ") {
        let mut counts = counts.split_whitespace();
        let ahead = counts
            .next()
            .and_then(|n| n.strip_prefix('+')?.parse().ok());
        let behind = counts
            .next()
            .and_then(|n| n.strip_prefix('-')?.parse().ok());
        *ahead_behind = ahead.zip(behind);
    }
}

/// The two-letter state and the path of a record with `count` fields before
/// its path, the state first: seven for a change, eight for a rename (its
/// score) and nine for a conflict (three stages' modes and names).
fn fields(rest: &[u8], count: usize) -> Option<(&[u8], &[u8])> {
    let mut parts = rest.splitn(count + 1, |byte| *byte == b' ');
    let xy = parts.next()?;
    for _ in 1..count {
        parts.next()?;
    }
    let path = parts.next()?;
    (xy.len() == 2).then_some((xy, path))
}

fn changed_mark(xy: &[u8]) -> Option<Mark> {
    match xy {
        [_, worktree] if *worktree != b'.' => Some(Mark::Changed),
        [index, _] if *index != b'.' => Some(Mark::Staged),
        _ => None,
    }
}

fn is_deleted(xy: &[u8]) -> bool {
    xy.contains(&b'D')
}

fn below_prefix<'a>(path: &'a [u8], prefix: &[u8]) -> Option<&'a [u8]> {
    if prefix.is_empty() {
        return Some(path);
    }
    path.strip_prefix(prefix)?.strip_prefix(b"/")
}

#[cfg(test)]
#[path = "git_tests.rs"]
mod tests;
