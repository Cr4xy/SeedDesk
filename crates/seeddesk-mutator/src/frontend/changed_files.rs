use super::*;
use crate::themed;
use seeddesk_core::application_performance_protocol::operations::Operations;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FileChange {
    Added,
    Modified,
    Deleted,
    Untracked,
}

impl FileChange {
    pub(crate) fn label(self) -> &'static str {
        match self {
            FileChange::Added => "Added",
            FileChange::Modified => "Changed",
            FileChange::Deleted => "Deleted",
            FileChange::Untracked => "Untracked",
        }
    }

    pub(crate) fn color(self) -> Color {
        match self {
            FileChange::Added | FileChange::Untracked => {
                themed(|palette| palette.review.file_added)
            }
            FileChange::Modified => themed(|palette| palette.review.file_modified),
            FileChange::Deleted => themed(|palette| palette.review.file_deleted),
        }
    }

    /// The change one `--name-status` letter stands for. `--no-renames` keeps
    /// the letters to additions, deletions, and the modifications everything
    /// else — a content change, a mode change, a type change — reads as.
    fn from_status(status: &str) -> Self {
        match status.chars().next() {
            Some('A') => FileChange::Added,
            Some('D') => FileChange::Deleted,
            _ => FileChange::Modified,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ChangedLines {
    pub(crate) added: usize,
    pub(crate) removed: usize,
}

impl ChangedLines {
    fn plus(self, other: Self) -> Self {
        Self {
            added: self.added.saturating_add(other.added),
            removed: self.removed.saturating_add(other.removed),
        }
    }
}

/// How many bytes of a file Git looks at before deciding it is binary, and so
/// how many this reads for the same decision. Mirrors Git's own
/// `FIRST_FEW_BYTES`.
pub(crate) const BINARY_SNIFF_BYTES: usize = 8000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OwnCommit {
    pub(crate) oid: String,
    pub(crate) subject: String,
    pub(crate) merge: bool,
    /// An unaccounted import, and any merge of more than two parents, is
    /// reviewed against its first parent. Accounted two-parent catch-up merges
    /// retain Git's resolution-only review.
    imported: bool,
    /// In a mixed merge or merge of more than two parents, paths brought by
    /// accounted sides are omitted.
    excluded_paths: Vec<String>,
    first_parent: Option<String>,
    /// The other parents of a merge that no one else accounts for: the work
    /// it imported, which a coordinator's card attributes commit by commit.
    imported_sides: Vec<String>,
}

impl OwnCommit {
    /// Whether the commit is a merge read against its first parent: one that
    /// brought in work nobody else accounts for, or a merge of more than two
    /// parents.
    pub(crate) fn imports(&self) -> bool {
        self.merge && self.imported
    }

    pub(crate) fn imported_from(&self) -> Option<(&str, &[String])> {
        let first = self.first_parent.as_deref()?;
        self.imports()
            .then_some((first, self.imported_sides.as_slice()))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PathTouches {
    /// The chat's own commits that touched the path, oldest first.
    pub(crate) commits: Vec<String>,
    pub(crate) uncommitted: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum WorktreeChange {
    #[default]
    None,
    /// The index or the worktree changes the path against HEAD.
    Tracked,
    Untracked,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ChangeReview {
    /// Nothing but this chat touched the file, so one comparison of the file
    /// as the chat found it with the file as its worktree holds it is exactly
    /// what the chat did to it.
    Net,
    /// Used when foreign work (merges or rebased/fast-forwarded history) also touched the file so a
    /// single diff isn't ours alone; reviews own commits oldest-first, then uncommitted worktree
    /// changes.
    Sequence {
        commits: Vec<OwnCommit>,
        worktree: WorktreeChange,
    },
    /// Pre-worktree diff for an unapplied official update: compares the merge-base with official
    /// history to canonical commit `target`, read from the canonical repository.
    Incoming { target: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ChangedFile {
    /// Repository-relative, which is how Git named it.
    pub(crate) path: String,
    /// The asset repository the file is in, by its configured name, or `None`
    /// for SeedDesk.
    pub(crate) repository: Option<String>,
    pub(crate) status: FileChange,
    /// How large the change is, or `None` for a file Git counts no lines in at
    /// all, which is a binary one.
    pub(crate) lines: Option<ChangedLines>,
    pub(crate) review: ChangeReview,
}

impl ChangedFile {
    pub(crate) fn label(&self) -> String {
        match &self.repository {
            Some(repository) => format!("{repository}/{}", self.path),
            None => self.path.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ChangedFilesRepository {
    pub(crate) name: String,
    pub(crate) worktree: PathBuf,
    /// The commit, or for a repository that had none the empty tree, that
    /// the chat's work in it is counted from.
    pub(crate) floor: String,
}

/// The tree with nothing in it, in the object format of the repository
/// `git` reads: what the work of a chat whose branch began in an empty
/// repository is counted from.
fn empty_tree(git: &crate::ChatGit) -> Result<String> {
    let mut command = git.repository().hash_object(&["-t", "tree", "--stdin"]);
    if let Ok(command) = &mut command {
        command.command_mut().stdin(std::process::Stdio::null());
    }
    Ok(git
        .stdout(command, "name the empty tree")?
        .trim()
        .to_owned())
}

/// Resolves the common Git dir from trusted host records—never from the worktree—using canonical
/// for SeedDesk (`None`) or the app-repository store clone for an asset repository.
pub(crate) fn chat_common_directory(
    canonical_root: &Path,
    repository: Option<&str>,
) -> Result<PathBuf> {
    match repository {
        None => Ok(crate::resolve_canonical_repository(canonical_root)?.1),
        Some(name) => {
            let locations = crate::asset_repository_locations()
                .context("this computer keeps no asset repositories")?;
            let name = seeddesk_asset_repositories::RepositoryName::parse(name)
                .with_context(|| format!("{name:?} names no asset repository"))?;
            Ok(locations.clone_directory(&name).join(".git"))
        }
    }
}

fn commit_in(git: &crate::ChatGit, oid: &str) -> Result<bool> {
    let expression = format!("{oid}^{{commit}}");
    crate::repository_succeeds(
        git.repository()
            .rev_parse(&["--verify", "--quiet", &expression]),
        "look for a commit this chat's card names",
    )
}

pub(super) fn is_full_oid(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// The largest answer a card read remembers. The questions asked again are
/// merge bases, ancestry checks, short lines of commits, and canonical's
/// branch log; a longer answer is asked for again rather than held.
const MAX_REMEMBERED_ANSWER_BYTES: usize = 256 * 1024;

/// Per-read Git answer cache keyed by args: each query spawns a sandboxed process and the range
/// rule repeats merge-base/ancestry checks, but nothing outlives one read since agents may
/// concurrently mutate the repo.
type RememberedAnswers = BTreeMap<Vec<String>, (Option<i32>, Vec<u8>)>;

pub(crate) struct CardGit {
    git: crate::ChatGit,
    answers: std::cell::RefCell<RememberedAnswers>,
    asked: std::cell::Cell<usize>,
    remembered: std::cell::Cell<usize>,
    wanted: Option<Arc<std::sync::atomic::AtomicBool>>,
}

impl CardGit {
    /// Opens `worktree` via `ChatGit` using host-recorded `common`/`worktree` paths; verifies the
    /// private gitdir names the worktree back and confines worktree reads to it.
    pub(crate) fn open(common: &Path, worktree: &Path) -> Result<Self> {
        Ok(Self {
            git: crate::ChatGit::open_for_reading(common, worktree)?,
            answers: std::cell::RefCell::new(BTreeMap::new()),
            asked: std::cell::Cell::new(0),
            remembered: std::cell::Cell::new(0),
            wanted: None,
        })
    }

    #[cfg(test)]
    pub(crate) fn for_test(worktree: &Path) -> Self {
        let common = crate::tests_prelude::test_git_stdout(
            worktree,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )
        .unwrap();
        Self::open(&fs::canonicalize(common.trim()).unwrap(), worktree).unwrap()
    }

    pub(crate) fn chat(&self) -> &crate::ChatGit {
        &self.git
    }

    #[cfg(test)]
    pub(crate) fn into_chat(self) -> crate::ChatGit {
        self.git
    }

    pub(crate) fn worktree(&self) -> &Path {
        self.git.tree().worktree_path()
    }

    pub(super) fn check_interest(&self) -> Result<()> {
        ensure!(
            self.wanted
                .as_ref()
                .is_none_or(|wanted| wanted.load(std::sync::atomic::Ordering::Acquire)),
            "the changed-files card no longer wants this authorship read"
        );
        Ok(())
    }

    pub(super) fn set_interest(&mut self, wanted: Arc<std::sync::atomic::AtomicBool>) {
        self.wanted = Some(wanted);
    }

    #[cfg(test)]
    pub(crate) fn questions(&self) -> (usize, usize) {
        (self.asked.get(), self.remembered.get())
    }
}

impl seeddesk_workflow::chat_range::GitReads for CardGit {
    fn read(&self, arguments: &[&str]) -> Result<seeddesk_workflow::chat_range::GitAnswer> {
        self.check_interest()?;
        let key = arguments
            .iter()
            .map(|argument| (*argument).to_owned())
            .collect::<Vec<_>>();
        self.asked.set(self.asked.get() + 1);
        if let Some((code, stdout)) = self.answers.borrow().get(&key) {
            self.remembered.set(self.remembered.get() + 1);
            return Ok(seeddesk_workflow::chat_range::GitAnswer {
                code: *code,
                stdout: stdout.clone(),
            });
        }
        let answer = seeddesk_workflow::chat_range::GitReads::read(&self.git, arguments)?;
        if answer.stdout.len() <= MAX_REMEMBERED_ANSWER_BYTES {
            self.answers
                .borrow_mut()
                .insert(key, (answer.code, answer.stdout.clone()));
        }
        Ok(answer)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RebaseRecord {
    pub(crate) before: String,
    pub(crate) after: String,
    pub(crate) onto: String,
}

/// Branch reflog history facts; fast-forwards leave an identical commit DAG to own commits, so only
/// the reflog records that the chat did not make them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct BranchHistoryFacts {
    /// The commit the branch was created from, when its first entry names one
    /// exactly. A chat forked from another chat begins on that chat's tip,
    /// and everything below it is that chat's work rather than this one's.
    pub(crate) created_from: Option<String>,
    /// Every fast-forward the branch took, keyed by the commit it was moved
    /// to and holding the commit it stood on before.
    pub(crate) fast_forwards: BTreeMap<String, String>,
    pub(crate) rebases: Vec<RebaseRecord>,
}

fn parse_branch_reflog_line(facts: &mut BranchHistoryFacts, index: usize, line: &str) {
    let Some((movement, message)) = line.split_once('\t') else {
        return;
    };
    let mut fields = movement.split_whitespace();
    let (Some(before), Some(after)) = (fields.next(), fields.next()) else {
        return;
    };
    if !is_full_oid(before) || !is_full_oid(after) {
        return;
    }
    if index == 0 {
        if let Some(origin) = message.strip_prefix("branch: Created from ") {
            let origin = origin.trim();
            if is_full_oid(origin) {
                facts.created_from = Some(origin.to_owned());
            }
        }
    }
    if message.starts_with("merge ") && message.contains(": Fast-forward") {
        facts
            .fast_forwards
            .insert(after.to_owned(), before.to_owned());
    } else if let Some(rest) = message.strip_prefix("rebase (finish): ") {
        if let Some((_, onto)) = rest.rsplit_once(" onto ") {
            let onto = onto.trim();
            if is_full_oid(onto) {
                facts.rebases.push(RebaseRecord {
                    before: before.to_owned(),
                    after: after.to_owned(),
                    onto: onto.to_owned(),
                });
            }
        }
    }
}

/// Parses Git reflog lines (`<old> <new> <who> <when>\t<msg>`) matching Git's fixed vocabulary:
/// `Created from`, `merge … Fast-forward`, and `rebase (finish) … onto`; other moves reflect
/// commits made on the branch.
#[cfg(test)]
pub(crate) fn parse_branch_reflog(text: &str) -> BranchHistoryFacts {
    let mut facts = BranchHistoryFacts::default();
    for (index, line) in text.lines().enumerate() {
        parse_branch_reflog_line(&mut facts, index, line);
    }
    facts
}

fn read_line_fallible(reader: &mut BufReader<fs::File>, out: &mut Vec<u8>) -> Result<usize> {
    let mut total = 0usize;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(total);
        }
        let (take, done) = match available.iter().position(|byte| *byte == b'\n') {
            Some(position) => (position + 1, true),
            None => (available.len(), false),
        };
        out.try_reserve(take)
            .context("Not enough memory to read this chat's branch reflog")?;
        out.extend_from_slice(&available[..take]);
        reader.consume(take);
        total += take;
        if done {
            return Ok(total);
        }
    }
}

/// The facts of the branch the worktree has checked out, or none for a
/// detached HEAD or a branch whose reflog is gone.
pub(crate) fn branch_history_facts(git: &crate::ChatGit) -> Result<BranchHistoryFacts> {
    let reference = git
        .stdout(
            git.tree().head_rev_parse(&["--symbolic-full-name", "HEAD"]),
            "name the branch this chat's worktree has checked out",
        )?
        .trim()
        .to_owned();
    if !reference.starts_with("refs/heads/") {
        return Ok(BranchHistoryFacts::default());
    }
    reference_history_facts(git.repository().path(), &reference)
}

/// The facts of one branch, by its full reference name, in the repository
/// whose common Git directory is `common`: every branch's reflog lives
/// there. A branch whose reflog is gone has none.
pub(crate) fn reference_history_facts(
    common: &Path,
    reference: &str,
) -> Result<BranchHistoryFacts> {
    reflog_facts_at(&common.join("logs").join(reference))
}

/// Reads branch reflog facts at `path` (regular files only, rejecting symlinks/FIFOs/devices) by
/// streaming line by line.
pub(crate) fn reflog_facts_at(path: &Path) -> Result<BranchHistoryFacts> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(BranchHistoryFacts::default());
        }
        Err(error) => {
            return Err(error)
                .with_context(|| format!("inspect this chat's branch reflog {}", path.display()));
        }
    };
    ensure!(
        metadata.file_type().is_file(),
        "this chat's branch reflog {} is not a regular file",
        path.display()
    );
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(BranchHistoryFacts::default());
        }
        Err(error) => {
            return Err(error)
                .with_context(|| format!("open this chat's branch reflog {}", path.display()));
        }
    };
    let opened = file
        .metadata()
        .with_context(|| format!("inspect this chat's branch reflog {}", path.display()))?;
    ensure!(
        opened.file_type().is_file(),
        "this chat's branch reflog {} is not a regular file",
        path.display()
    );
    let mut reader = BufReader::new(file);
    let mut facts = BranchHistoryFacts::default();
    let mut line = Vec::new();
    let mut index = 0usize;
    loop {
        line.clear();
        let read = read_line_fallible(&mut reader, &mut line)
            .with_context(|| format!("read this chat's branch reflog {}", path.display()))?;
        if read == 0 {
            break;
        }
        if line.last() == Some(&b'\n') {
            line.pop();
        }
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        let text = std::str::from_utf8(&line)
            .with_context(|| format!("read this chat's branch reflog {}", path.display()))?;
        parse_branch_reflog_line(&mut facts, index, text);
        index += 1;
    }
    Ok(facts)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LineCommit {
    pub(super) oid: String,
    pub(super) parents: Vec<String>,
    subject: String,
}

/// Returns first-parent commits from `from` down to (excluding) `floor`'s ancestry, newest first;
/// excluding `^floor` stops whether `floor` is met on a first parent or a merge's other side.
fn first_parent_line(
    git: &crate::ChatGit,
    from: &str,
    floor: Option<&str>,
) -> Result<Vec<LineCommit>> {
    // A branch started in an empty repository has no floor commit beneath it.
    let excluded = floor.map(|floor| format!("^{floor}"));
    let mut arguments = vec!["--first-parent", "--format=%H%x1f%P%x1f%s", from];
    arguments.extend(excluded.as_deref());
    arguments.push("--");
    let output = git.streaming_stdout(
        git.repository().log(&arguments),
        "follow this chat's own line of commits",
    )?;
    let mut commits = Vec::new();
    for line in output.lines() {
        let mut fields = line.splitn(3, '\x1f');
        let (Some(oid), Some(parents), Some(subject)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        commits.push(LineCommit {
            oid: oid.to_owned(),
            parents: parents.split_whitespace().map(ToOwned::to_owned).collect(),
            subject: subject.to_owned(),
        });
    }
    Ok(commits)
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ForeignWork {
    /// What a merge on the chat's line brought in from its other side,
    /// counted from where the two sides parted.
    Merged { ours: String, theirs: String },
    /// A stretch the branch was moved over rather than built: from the commit
    /// it stood on to the commit it was fast-forwarded or rebased onto.
    Moved { from: String, to: String },
}

impl ForeignWork {
    fn touched_paths(&self, card: &CardGit) -> Result<BTreeSet<String>> {
        let git = card.chat();
        let repository = git.repository();
        let output = match self {
            // What `ours...theirs` compares: where the two sides parted,
            // against the other side.
            ForeignWork::Merged { ours, theirs } => {
                let parted = foreign_merge_base(card, ours, theirs)?;
                git.streaming_stdout(
                    repository.diff_tree(&[
                        "-r",
                        "--no-renames",
                        "--name-only",
                        "-z",
                        &parted,
                        theirs,
                        "--",
                    ]),
                    "list the paths a merge brought into this chat",
                )?
            }
            ForeignWork::Moved { from, to } => git.streaming_stdout(
                repository.diff_tree(&["-r", "--no-renames", "--name-only", "-z", from, to, "--"]),
                "list the paths a stretch of history this chat was moved onto changed",
            )?,
        };
        Ok(nul_paths(&output).map(ToOwned::to_owned).collect())
    }
}

/// Where a merge's two sides parted, reusing the `merge-base --all` answer
/// `own_line` already cached in `card` whenever it named a single commit.
fn foreign_merge_base(card: &CardGit, ours: &str, theirs: &str) -> Result<String> {
    let answer = seeddesk_workflow::chat_range::GitReads::read(
        card,
        &["merge-base", "--all", ours, theirs],
    )?;
    if answer.code == Some(0) {
        let shared = String::from_utf8(answer.stdout)
            .context("find where a merge's sides parted answered non-UTF-8")?
            .trim()
            .to_owned();
        if !shared.is_empty() && shared.lines().count() == 1 {
            return Ok(shared);
        }
    }
    Ok(card
        .chat()
        .stdout(
            card.chat().repository().merge_base(&[ours, theirs]),
            "find where a merge's sides parted",
        )?
        .trim()
        .to_owned())
}

/// The chat's own line: its commits, newest first, and every stretch of
/// foreign work that stands beside or beneath them.
pub(super) struct OwnLine {
    pub(super) commits: Vec<LineCommit>,
    foreign: Vec<ForeignWork>,
}

/// Walks first-parent commits from `head` to `floor`, jumping over reflog-recorded fast-forwards
/// (restarting from the prior tip, which may hang off a merge's non-first parent) and rebases
/// (skipping `onto`..merge-base as moved foreign work).
pub(super) fn own_line(
    git: &CardGit,
    head: &str,
    floor: Option<&str>,
    facts: &BranchHistoryFacts,
    canonical_reference: &str,
) -> Result<OwnLine> {
    let mut jumps: BTreeMap<String, String> = BTreeMap::new();
    for rebase in &facts.rebases {
        git.check_interest()?;
        let Ok(parted) = git.chat().stdout(
            git.chat()
                .repository()
                .merge_base(&[&rebase.before, &rebase.after]),
            "find where a rebase's old and new tips part",
        ) else {
            // A rebase whose replaced tip is gone can no longer say what it
            // replayed; the line is then read as it stands.
            continue;
        };
        let parted = parted.trim().to_owned();
        if !parted.is_empty()
            && parted != rebase.onto
            && floor.is_some_and(|floor| {
                seeddesk_workflow::chat_range::subtractable_side(
                    git,
                    floor,
                    floor,
                    &rebase.onto,
                    Some(canonical_reference),
                )
            })
        {
            jumps.insert(rebase.onto.clone(), parted);
        }
    }
    for (to, from) in &facts.fast_forwards {
        if floor.is_some_and(|floor| {
            seeddesk_workflow::chat_range::subtractable_side(
                git,
                floor,
                floor,
                to,
                Some(canonical_reference),
            )
        }) {
            jumps.insert(to.clone(), from.clone());
        }
    }

    let mut commits: Vec<LineCommit> = Vec::new();
    let mut seen_commits = BTreeSet::new();
    let mut foreign = Vec::new();
    let mut cursor = head.to_owned();
    let mut jumped = BTreeSet::new();
    loop {
        let mut next = None;
        git.check_interest()?;
        for commit in first_parent_line(git.chat(), &cursor, floor)? {
            if let Some(from) = jumps.get(&commit.oid) {
                if jumped.insert(commit.oid.clone()) {
                    next = Some((from.clone(), commit.oid));
                }
                break;
            }
            if seen_commits.insert(commit.oid.clone()) {
                commits.push(commit);
            }
        }
        let Some((from, to)) = next else {
            break;
        };
        foreign.push(ForeignWork::Moved {
            from: from.clone(),
            to,
        });
        cursor = from;
    }
    for commit in &commits {
        if let Some((ours, others)) = commit.parents.split_first() {
            for theirs in others {
                if floor.is_some_and(|floor| {
                    seeddesk_workflow::chat_range::subtractable_side(
                        git,
                        floor,
                        ours,
                        theirs,
                        Some(canonical_reference),
                    )
                }) {
                    foreign.push(ForeignWork::Merged {
                        ours: ours.clone(),
                        theirs: theirs.clone(),
                    });
                }
            }
        }
    }
    Ok(OwnLine { commits, foreign })
}

/// One `git log` over exactly `oids`, in that order, with `arguments`
/// choosing what is written for each. The commits go in on standard input
/// because a chat's line may be far longer than a command line.
fn log_exactly(
    git: &crate::ChatGit,
    oids: &[&str],
    remerge: bool,
    arguments: &[&str],
    description: &str,
) -> Result<String> {
    let mut log = vec![
        "--no-walk=unsorted",
        "--stdin",
        "--no-renames",
        if remerge {
            "--diff-merges=remerge"
        } else {
            "--diff-merges=first-parent"
        },
    ];
    log.extend(arguments);
    // Chunk stdin so very long commit lines stay within the auxiliary stdin limit.
    let batches = crate::stdin_line_batches(oids)?;
    if batches.is_empty() {
        return Ok(String::new());
    }
    let mut combined = Vec::new();
    for (_, input) in batches {
        let mut command = git.repository().log(&log)?.into_command();
        let output = crate::streaming_command_bytes_with_input(
            &mut command,
            description,
            input.as_bytes(),
            Duration::from_secs(120),
        )?;
        if !output.status.success() {
            return Err(command_failure(description, &output));
        }
        if combined.is_empty() {
            combined = output.stdout;
        } else {
            combined
                .try_reserve(output.stdout.len())
                .context("Not enough memory to read the changes; the files are unchanged")?;
            combined.extend_from_slice(&output.stdout);
        }
    }
    String::from_utf8(combined).with_context(|| format!("{description} returned non-UTF-8 output"))
}

type CommitStatuses = BTreeMap<String, Vec<(String, FileChange)>>;
type CommitCounts = BTreeMap<String, BTreeMap<String, Option<ChangedLines>>>;

/// Maximum bytes of literal pathspec arguments carried by one Git invocation.
/// Keeps scoped queries in a single command safely below `ARG_MAX`; larger
/// path sets run one unscoped query instead of spawning many Git processes.
const MAX_PATHSPEC_BATCH_BYTES: usize = 64 * 1024;

/// Format `paths` as `:(literal)` pathspecs when they fit in one command
/// within [`MAX_PATHSPEC_BATCH_BYTES`], or `None` when the list is larger.
fn single_literal_pathspec_batch(paths: &[&str]) -> Option<Vec<String>> {
    let mut specs = Vec::new();
    let mut bytes = 0usize;
    for path in paths {
        let spec = format!(":(literal){path}");
        let spec_bytes = spec.len().saturating_add(1);
        if bytes.saturating_add(spec_bytes) > MAX_PATHSPEC_BATCH_BYTES {
            return None;
        }
        bytes = bytes.saturating_add(spec_bytes);
        specs.push(spec);
    }
    Some(specs)
}

fn diff_tree_numstat(
    git: &crate::ChatGit,
    from: &str,
    to: &str,
    paths: Option<&[&str]>,
    description: &str,
) -> Result<BTreeMap<String, Option<ChangedLines>>> {
    let scoped = paths.and_then(single_literal_pathspec_batch);
    let mut arguments = vec!["-r", "--no-renames", "--numstat", "-z", from, to, "--"];
    if let Some(batch) = &scoped {
        arguments.extend(batch.iter().map(String::as_str));
    }
    let output = git.streaming_stdout(git.repository().diff_tree(&arguments), description)?;
    Ok(numstat_lines(&output))
}

fn worktree_diff_numstat(
    git: &crate::ChatGit,
    against: &str,
    paths: Option<&[&str]>,
    description: &str,
) -> Result<BTreeMap<String, Option<ChangedLines>>> {
    let scoped = paths.and_then(single_literal_pathspec_batch);
    let mut arguments = vec!["--no-renames", "--numstat", "-z", against, "--"];
    if let Some(batch) = &scoped {
        arguments.extend(batch.iter().map(String::as_str));
    }
    let output = git.streaming_stdout(git.tree().diff(&arguments), description)?;
    Ok(numstat_lines(&output))
}

/// Whether `commit` can share one `--diff-merges=first-parent` `git log`
/// invocation rather than running `--diff-merges=remerge` alone.
fn batched_own_commit(commit: &OwnCommit) -> bool {
    !commit.merge || commit.imported
}

/// Read the changed paths of every commit in `commits`, plus line counts for
/// any independently accounted two-parent merge that runs
/// `--diff-merges=remerge`.
///
/// Ordinary commits, unaccounted imports, and merges of more than two parents
/// are read against their first parent with `--name-status` only, deferring
/// `--numstat` until the card knows which listed files need per-commit line
/// counts, and accounted-side exclusions are filtered in memory so large
/// exclusion sets never hit `ARG_MAX`. Independently accounted two-parent
/// merges must run `--diff-merges=remerge` alone (Git only answers a
/// resolution diff reliably for the first commit an invocation handles), and
/// re-executing the 3-way merge dominates their runtime, so they read
/// `--raw --numstat` in one pass and never remerge a second time.
fn own_commit_listing(
    git: &crate::ChatGit,
    commits: &[OwnCommit],
) -> Result<(CommitStatuses, CommitCounts)> {
    let mut statuses: CommitStatuses = BTreeMap::new();
    let mut counts: CommitCounts = BTreeMap::new();
    let plain = commits
        .iter()
        .filter(|commit| batched_own_commit(commit))
        .map(|commit| commit.oid.as_str())
        .collect::<Vec<_>>();
    if !plain.is_empty() {
        let text = log_exactly(
            git,
            &plain,
            false,
            &["-z", "--name-status", "--format=%H", "--"],
            "list the paths this chat's own commits changed",
        )?;
        statuses.extend(own_commit_statuses(&text));
        for merge in commits
            .iter()
            .filter(|commit| commit.imported && !commit.excluded_paths.is_empty())
        {
            let excluded: BTreeSet<&str> =
                merge.excluded_paths.iter().map(String::as_str).collect();
            if let Some(records) = statuses.get_mut(&merge.oid) {
                records.retain(|(path, _)| !excluded.contains(path.as_str()));
            }
        }
    }
    for merge in commits.iter().filter(|commit| !batched_own_commit(commit)) {
        let text = log_exactly(
            git,
            &[merge.oid.as_str()],
            true,
            &["-z", "--raw", "--numstat", "--format=%H", "--"],
            "list the paths and lines a merge's own resolution changed",
        )?;
        let (merge_statuses, merge_counts) = own_commit_raw_and_numstat(&text);
        statuses.extend(merge_statuses);
        counts.extend(merge_counts);
    }
    Ok((statuses, counts))
}

/// Fills `--numstat` counts for non-remerge commits touching listed paths; commits absent from
/// `counts` all diff against their first parent, so they share one query (scoped to `paths` when
/// they fit in one command, unscoped otherwise).
fn own_commit_counts_for_paths(
    git: &crate::ChatGit,
    commits: &[&str],
    paths: &[&str],
    counts: &mut CommitCounts,
) -> Result<()> {
    if commits.is_empty() || paths.is_empty() {
        return Ok(());
    }
    let scoped = single_literal_pathspec_batch(paths);
    let mut arguments = vec!["-z", "--numstat", "--format=%H", "--"];
    if let Some(batch) = &scoped {
        arguments.extend(batch.iter().map(String::as_str));
    }
    let text = log_exactly(
        git,
        commits,
        false,
        &arguments,
        "count the lines this chat's own commits moved",
    )?;
    for (oid, per_path) in own_commit_counts(&text) {
        counts.entry(oid).or_default().extend(per_path);
    }
    Ok(())
}

/// A `-z` log's tokens after the one that names a commit: the commit's own
/// name carries the NUL that ends the log header, and Git then writes one
/// newline before the first record of its diff.
fn commit_header(token: &str) -> Option<&str> {
    let trimmed = token.strip_prefix('\n').unwrap_or(token);
    is_full_oid(trimmed).then_some(trimmed)
}

/// Parses `-z --raw --numstat --format=%H` output (requiring `--no-renames`): `--raw` records start
/// with `:` (`:<meta> <status>\0<path>\0`) and `--numstat` records start with digits or `-`
/// (`<add>\t<del>\t<path>\0`).
pub(crate) fn own_commit_raw_and_numstat(output: &str) -> (CommitStatuses, CommitCounts) {
    let mut statuses: CommitStatuses = BTreeMap::new();
    let mut counts: CommitCounts = BTreeMap::new();
    let mut tokens = output.split('\0');
    let mut current: Option<String> = None;
    let mut after_header = false;
    while let Some(token) = tokens.next() {
        if let Some(oid) = commit_header(token) {
            statuses.entry(oid.to_owned()).or_default();
            counts.entry(oid.to_owned()).or_default();
            current = Some(oid.to_owned());
            after_header = true;
            continue;
        }
        let record = if after_header {
            after_header = false;
            token.strip_prefix('\n').unwrap_or(token)
        } else {
            token
        };
        if record.is_empty() {
            continue;
        }
        if let Some(raw) = record.strip_prefix(':') {
            let Some(status) = raw.split_whitespace().last() else {
                continue;
            };
            let Some(path) = tokens.next() else {
                break;
            };
            if let Some(records) = current.as_ref().and_then(|oid| statuses.get_mut(oid)) {
                records.push((path.to_owned(), FileChange::from_status(status)));
            }
        } else if let Some((path, lines)) = parse_numstat_record(record) {
            if let Some(counted) = current.as_ref().and_then(|oid| counts.get_mut(oid)) {
                counted.insert(path, lines);
            }
        }
    }
    (statuses, counts)
}

pub(crate) fn own_commit_statuses(output: &str) -> CommitStatuses {
    let mut statuses: CommitStatuses = BTreeMap::new();
    let mut tokens = output.split('\0');
    let mut current: Option<String> = None;
    while let Some(token) = tokens.next() {
        if let Some(oid) = commit_header(token) {
            statuses.entry(oid.to_owned()).or_default();
            current = Some(oid.to_owned());
            continue;
        }
        let status = token.strip_prefix('\n').unwrap_or(token);
        if status.is_empty() {
            continue;
        }
        let Some(path) = tokens.next() else {
            break;
        };
        if let Some(records) = current.as_ref().and_then(|oid| statuses.get_mut(oid)) {
            records.push((path.to_owned(), FileChange::from_status(status)));
        }
    }
    statuses
}

pub(crate) fn own_commit_counts(output: &str) -> CommitCounts {
    let mut counts: CommitCounts = BTreeMap::new();
    let mut current: Option<String> = None;
    for token in output.split('\0') {
        if let Some(oid) = commit_header(token) {
            counts.entry(oid.to_owned()).or_default();
            current = Some(oid.to_owned());
            continue;
        }
        let record = token.strip_prefix('\n').unwrap_or(token);
        if record.is_empty() {
            continue;
        }
        if let Some(counted) = current.as_ref().and_then(|oid| counts.get_mut(oid)) {
            if let Some((path, lines)) = parse_numstat_record(record) {
                counted.insert(path, lines);
            }
        }
    }
    counts
}

fn parse_numstat_record(record: &str) -> Option<(String, Option<ChangedLines>)> {
    let mut fields = record.splitn(3, '\t');
    let (Some(added), Some(removed), Some(path)) = (fields.next(), fields.next(), fields.next())
    else {
        return None;
    };
    let lines = match (added.parse::<usize>(), removed.parse::<usize>()) {
        (Ok(added), Ok(removed)) => Some(ChangedLines { added, removed }),
        _ => None,
    };
    Some((path.to_owned(), lines))
}

/// Parses `git diff --numstat -z` records (`<added>\t<removed>\t<path>\0`, requiring
/// `--no-renames`); `-` for both counts indicates a binary file (`None`).
pub(crate) fn numstat_lines(output: &str) -> BTreeMap<String, Option<ChangedLines>> {
    let mut counts = BTreeMap::new();
    for record in output.split('\0').filter(|record| !record.is_empty()) {
        if let Some((path, lines)) = parse_numstat_record(record) {
            counts.insert(path, lines);
        }
    }
    counts
}

fn name_status_changes(output: &str) -> BTreeMap<String, FileChange> {
    let mut changes = BTreeMap::new();
    let mut fields = output.split('\0').filter(|field| !field.is_empty());
    while let (Some(status), Some(path)) = (fields.next(), fields.next()) {
        changes.insert(path.to_owned(), FileChange::from_status(status));
    }
    changes
}

/// Streams an untracked regular file to match Git's diff count (counting a trailing line without
/// newline, skipping binary files); missing, unbounded, symlink, or special files return `None`
/// rather than failing the whole card.
pub(crate) fn untracked_lines(path: &Path) -> Option<ChangedLines> {
    // `ls-files` may list symlinks or FIFOs (blocking `open()` forever, or escaping the worktree);
    // check `symlink_metadata` first and re-verify the opened descriptor to defeat TOCTOU
    // replacement.
    if !fs::symlink_metadata(path).ok()?.file_type().is_file() {
        return None;
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    if !file.metadata().ok()?.file_type().is_file() {
        return None;
    }
    let mut reader = BufReader::new(file);
    let mut added = 0usize;
    let mut sniffed = 0usize;
    let mut ended_with_newline = true;
    loop {
        let chunk = reader.fill_buf().ok()?;
        if chunk.is_empty() {
            break;
        }
        let looked = chunk.len().min(BINARY_SNIFF_BYTES.saturating_sub(sniffed));
        if chunk[..looked].contains(&0) {
            return None;
        }
        sniffed += looked;
        added = added.saturating_add(chunk.iter().filter(|byte| **byte == b'\n').count());
        ended_with_newline = chunk[chunk.len() - 1] == b'\n';
        let consumed = chunk.len();
        reader.consume(consumed);
    }
    if !ended_with_newline {
        added = added.saturating_add(1);
    }
    Some(ChangedLines { added, removed: 0 })
}

#[derive(Default)]
struct PathHistory {
    /// What each of the chat's own commits that touched the path did to it,
    /// oldest first, then what the worktree does to it.
    events: Vec<FileChange>,
    commits: Vec<OwnCommit>,
    worktree: WorktreeChange,
}

/// File added then deleted is intentionally reported as `Deleted` (with its diff showing both),
/// checked before `Added`.
fn net_status(events: &[FileChange]) -> FileChange {
    if events.last() == Some(&FileChange::Deleted) {
        FileChange::Deleted
    } else if events.first() == Some(&FileChange::Added) {
        FileChange::Added
    } else {
        FileChange::Modified
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ChatWork {
    /// The commit the chat's work is counted from: where its branch began,
    /// or its recorded base when the branch cannot say.
    pub(crate) floor: String,
    /// The chat's own commits, oldest first.
    pub(crate) commits: Vec<OwnCommit>,
    pub(crate) files: Vec<ChangedFile>,
    pub(crate) touches: BTreeMap<String, PathTouches>,
    pub(crate) uncommitted: bool,
    pub(crate) timings: ChatWorkTimings,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ChatWorkTimings {
    /// Following the chat's own line down its branch, and deciding which of
    /// its merges brought in work of its own: its range.
    pub(crate) range: Duration,
    pub(crate) files: Duration,
}

/// Computes a chat's own commits and changed paths (excluding foreign fast-forwards/rebases and
/// catch-up merge sides) using `--no-optional-locks` to avoid contending with the chat's agent for
/// the index lock; falls back to base-branch merge-base if `recorded_base` was rewritten, or empty
/// tree if the repo had no commits.
#[cfg(test)]
pub(crate) fn chat_work(
    worktree: &Path,
    recorded_base: &str,
    base_branch: &str,
) -> Result<ChatWork> {
    chat_work_with(&CardGit::for_test(worktree), recorded_base, base_branch)
}

pub(crate) fn chat_work_with(
    card: &CardGit,
    recorded_base: &str,
    base_branch: &str,
) -> Result<ChatWork> {
    let git = card.chat();
    let worktree = card.worktree();
    let range_span = super::operation_performance::background_span(Operation::ChangedFilesRange);
    let started = seeddesk_core::clock::measurement();
    let born_head = git.head_if_born()?;
    let born = born_head.is_some();
    let unborn_base = crate::is_unborn_start(recorded_base);
    let empty = if born && !unborn_base {
        None
    } else {
        Some(empty_tree(git)?)
    };
    let head = match (&empty, born_head) {
        (Some(empty), None) => empty.clone(),
        (_, Some(head)) => head,
        (None, None) => unreachable!("an unborn branch always counts from the empty tree"),
    };
    // A branch with no commit yet has no history to read, and Git cannot
    // name it from `HEAD` until its first commit.
    let facts = if born {
        branch_history_facts(git)?
    } else {
        BranchHistoryFacts::default()
    };
    let floor = match (facts.created_from.as_deref(), &empty) {
        (Some(origin), _) if commit_in(git, origin)? => origin.to_owned(),
        (_, Some(empty)) if unborn_base => empty.clone(),
        _ if !commit_in(git, recorded_base)? => {
            crate::base_branch_merge_base_in(git.repository(), base_branch, &head)?.with_context(
                || {
                    format!(
                        "this chat's starting commit is no longer in the repository, and its base \
                         branch {base_branch} is gone or shares no history with it, so there is \
                         nothing left to measure its work against"
                    )
                },
            )?
        }
        _ => recorded_base.to_owned(),
    };
    let floor_is_empty = empty.as_ref() == Some(&floor);
    let canonical = crate::accounted_canonical_reference(base_branch);
    let line = if born {
        own_line(
            card,
            &head,
            (!floor_is_empty).then_some(floor.as_str()),
            &facts,
            &canonical,
        )?
    } else {
        OwnLine {
            commits: Vec::new(),
            foreign: Vec::new(),
        }
    };
    let commits = line
        .commits
        .iter()
        .rev()
        .map(|commit| -> Result<OwnCommit> {
            let sides = commit.parents.get(1..).unwrap_or_default();
            let imported_sides = sides
                .iter()
                .filter(|side| {
                    !seeddesk_workflow::chat_range::subtractable_side(
                        card,
                        &floor,
                        &commit.parents[0],
                        side,
                        Some(&canonical),
                    )
                })
                .cloned()
                .collect::<Vec<_>>();
            // Git rebuilds no merge of more than two parents, so such a merge
            // is read against its first parent, less what its accounted sides
            // brought.
            let imported = !imported_sides.is_empty() || commit.parents.len() > 2;
            let mut excluded_paths = BTreeSet::new();
            if imported {
                if let Some(first_parent) = commit.parents.first() {
                    let those = seeddesk_workflow::chat_range::merged_in_commits_since(
                        card,
                        &floor,
                        first_parent,
                        &commit.oid,
                        Some(&canonical),
                    )?;
                    if !those.is_empty() {
                        let all = name_status_changes(&git.streaming_stdout(
                            git.repository().diff_tree(&[
                                "-r",
                                "--no-renames",
                                "--name-status",
                                "-z",
                                first_parent,
                                &commit.oid,
                                "--",
                            ]),
                            "list paths the merge imported",
                        )?);
                        let kept = seeddesk_workflow::chat_range::paths_less_merged_in(
                            card,
                            first_parent,
                            seeddesk_workflow::chat_range::OwnTree::Commit(&commit.oid),
                            all.keys().cloned().collect(),
                            &those,
                        )?
                        .into_iter()
                        .collect::<BTreeSet<_>>();
                        excluded_paths
                            .extend(all.keys().filter(|path| !kept.contains(*path)).cloned());
                    }
                }
            }
            Ok(OwnCommit {
                oid: commit.oid.clone(),
                subject: commit.subject.clone(),
                merge: commit.parents.len() > 1,
                imported,
                excluded_paths: excluded_paths.into_iter().collect(),
                first_parent: commit.parents.first().cloned(),
                imported_sides,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let range = seeddesk_core::clock::measured_since(started);
    drop(range_span);
    let _files_span = super::operation_performance::background_span(Operation::ChangedFilesFiles);
    let listing = seeddesk_core::clock::measurement();
    let (statuses, mut counts) = own_commit_listing(git, &commits)?;
    // Comparisons with what the worktree holds run confined to the chat's
    // own places; an unborn branch compares with the empty tree's id.
    let against_head = head.as_str();
    let worktree_changes = name_status_changes(
        &git.streaming_stdout(
            git.tree()
                .diff(&["--no-renames", "--name-status", "-z", against_head, "--"]),
            "list this chat's uncommitted changes",
        )?,
    );
    let untracked = git.streaming_stdout(
        git.tree()
            .ls_files(&["--others", "--exclude-standard", "-z"]),
        "list this chat's untracked files",
    )?;

    let mut histories: BTreeMap<String, PathHistory> = BTreeMap::new();
    for commit in &commits {
        let Some(records) = statuses.get(&commit.oid) else {
            continue;
        };
        for (path, change) in records {
            let history = histories.entry(path.clone()).or_default();
            history.events.push(*change);
            history.commits.push(commit.clone());
        }
    }
    for (path, change) in &worktree_changes {
        let history = histories.entry(path.clone()).or_default();
        history.events.push(*change);
        history.worktree = WorktreeChange::Tracked;
    }
    for path in nul_paths(&untracked) {
        let history = histories.entry(path.to_owned()).or_default();
        if history.worktree == WorktreeChange::None {
            history.events.push(FileChange::Added);
            history.worktree = WorktreeChange::Untracked;
        }
    }
    let uncommitted = !worktree_changes.is_empty() || nul_paths(&untracked).next().is_some();

    let listed: Vec<(String, PathHistory)> = histories.into_iter().collect();
    let touches = listed
        .iter()
        .map(|(path, history)| {
            (
                path.clone(),
                PathTouches {
                    commits: history
                        .commits
                        .iter()
                        .map(|commit| commit.oid.clone())
                        .collect(),
                    uncommitted: history.worktree != WorktreeChange::None,
                },
            )
        })
        .collect();

    let mut foreign_paths = BTreeSet::new();
    if !line.foreign.is_empty()
        && listed
            .iter()
            .any(|(_, history)| history.worktree != WorktreeChange::Untracked)
    {
        for work in &line.foreign {
            foreign_paths.extend(work.touched_paths(card)?);
        }
    }

    // Net-diff line counts must match the floor-to-worktree comparison shown on the card; when born
    // with no tracked worktree diffs, compare the two trees directly instead of scanning the
    // worktree.
    let net_candidates: Vec<&str> = listed
        .iter()
        .filter(|(path, history)| {
            history.worktree != WorktreeChange::Untracked && !foreign_paths.contains(path)
        })
        .map(|(path, _)| path.as_str())
        .collect();
    let net_scope = (!line.foreign.is_empty()).then_some(net_candidates.as_slice());
    let net_counts = if net_candidates.is_empty() {
        BTreeMap::new()
    } else if born && worktree_changes.is_empty() {
        diff_tree_numstat(
            git,
            &floor,
            &head,
            net_scope,
            "count the lines this chat's changed files moved",
        )?
    } else {
        worktree_diff_numstat(
            git,
            &floor,
            net_scope,
            "count the lines this chat's changed files moved",
        )?
    };

    // Per-commit/uncommitted `--numstat` counts are only fetched for listed paths falling back to
    // `Sequence` review: foreign-touched, recreated as untracked, or net-unchanged (e.g.
    // add-then-delete).
    let mut sequence_commit_oids: BTreeSet<&str> = BTreeSet::new();
    let mut sequence_commit_paths: BTreeSet<&str> = BTreeSet::new();
    let mut sequence_worktree_paths: Vec<&str> = Vec::new();
    for (path, history) in &listed {
        let is_pure_untracked =
            history.commits.is_empty() && history.worktree == WorktreeChange::Untracked;
        if is_pure_untracked {
            continue;
        }
        let has_net = history.worktree != WorktreeChange::Untracked
            && !foreign_paths.contains(path)
            && net_counts.contains_key(path);
        if has_net {
            continue;
        }
        for commit in &history.commits {
            if !counts.contains_key(&commit.oid) {
                sequence_commit_oids.insert(commit.oid.as_str());
                sequence_commit_paths.insert(path.as_str());
            }
        }
        if history.worktree == WorktreeChange::Tracked {
            sequence_worktree_paths.push(path.as_str());
        }
    }
    if !sequence_commit_oids.is_empty() {
        let needed_commits: Vec<&str> = commits
            .iter()
            .filter(|commit| sequence_commit_oids.contains(commit.oid.as_str()))
            .map(|commit| commit.oid.as_str())
            .collect();
        let needed_paths: Vec<&str> = sequence_commit_paths.into_iter().collect();
        own_commit_counts_for_paths(git, &needed_commits, &needed_paths, &mut counts)?;
    }
    let worktree_counts = if sequence_worktree_paths.is_empty() {
        BTreeMap::new()
    } else {
        worktree_diff_numstat(
            git,
            against_head,
            Some(&sequence_worktree_paths),
            "count the lines this chat's uncommitted changes moved",
        )?
    };

    let files = listed
        .into_iter()
        .map(|(path, history)| {
            let status =
                if history.commits.is_empty() && history.worktree == WorktreeChange::Untracked {
                    FileChange::Untracked
                } else {
                    net_status(&history.events)
                };
            if status == FileChange::Untracked {
                let lines = untracked_lines(&worktree.join(&path));
                return ChangedFile {
                    path,
                    repository: None,
                    status,
                    lines,
                    review: ChangeReview::Net,
                };
            }
            let net = (!foreign_paths.contains(&path)
                && history.worktree != WorktreeChange::Untracked)
                .then(|| net_counts.get(&path).copied())
                .flatten();
            match net {
                Some(lines) => ChangedFile {
                    path,
                    repository: None,
                    status,
                    lines,
                    review: ChangeReview::Net,
                },
                None => {
                    let committed_lines = history.commits.iter().try_fold(
                        ChangedLines::default(),
                        |total, commit| {
                            let moved = counts
                                .get(&commit.oid)
                                .and_then(|counted| counted.get(&path))
                                .copied()
                                .flatten()?;
                            Some(total.plus(moved))
                        },
                    );
                    let worktree_lines = match history.worktree {
                        WorktreeChange::None => Some(ChangedLines::default()),
                        WorktreeChange::Tracked => worktree_counts
                            .get(&path)
                            .copied()
                            .unwrap_or(Some(ChangedLines::default())),
                        WorktreeChange::Untracked => untracked_lines(&worktree.join(&path)),
                    };
                    let lines = match (committed_lines, worktree_lines) {
                        (Some(committed), Some(uncommitted)) => Some(committed.plus(uncommitted)),
                        _ => None,
                    };
                    ChangedFile {
                        path,
                        repository: None,
                        status,
                        lines,
                        review: ChangeReview::Sequence {
                            commits: history.commits,
                            worktree: history.worktree,
                        },
                    }
                }
            }
        })
        .collect();
    Ok(ChatWork {
        floor,
        commits,
        files,
        touches,
        uncommitted,
        timings: ChatWorkTimings {
            range,
            files: seeddesk_core::clock::measured_since(listing),
        },
    })
}

/// Returns paths modified beyond a clean parent re-merge (the merge's conflict resolution); queries
/// one merge per invocation due to Git's `--diff-merges=remerge` multi-commit limitation.
pub(super) fn merge_resolution_paths_checked(
    git: &crate::ChatGit,
    merges: &[String],
    check: &impl Fn() -> Result<()>,
) -> Result<BTreeMap<String, BTreeSet<String>>> {
    let mut resolutions = BTreeMap::new();
    for merge in merges {
        check()?;
        let output = log_exactly(
            git,
            &[merge.as_str()],
            true,
            &["-z", "--name-status", "--format=%H", "--"],
            "list the paths a merge's own resolution changed",
        )?;
        let paths = own_commit_statuses(&output)
            .into_values()
            .flatten()
            .map(|(path, _)| path)
            .collect();
        resolutions.insert(merge.clone(), paths);
    }
    Ok(resolutions)
}

fn commit_exists(repository: &Path, oid: &str) -> Result<bool> {
    let expression = format!("{oid}^{{commit}}");
    crate::checkout_git_status(
        repository,
        &["rev-parse", "--verify", "--quiet", &expression],
        "look for a commit this chat's work is counted from",
    )
}

pub(crate) fn describe_chat_work(floor: &str, commits: usize, uncommitted: bool) -> String {
    let since = format!("What this chat did since {}", short_oid(floor));
    match (commits, uncommitted) {
        (0, false) => format!("{since}: nothing yet"),
        (0, true) => format!("{since}: uncommitted changes only"),
        (1, false) => format!("{since}: 1 commit"),
        (1, true) => format!("{since}: 1 commit and uncommitted changes"),
        (commits, false) => format!("{since}: {commits} commits"),
        (commits, true) => format!("{since}: {commits} commits and uncommitted changes"),
    }
}

pub(crate) fn describe_app_work(repository: &str, commits: usize, uncommitted: bool) -> String {
    let work = match (commits, uncommitted) {
        (0, false) => "nothing yet".to_owned(),
        (0, true) => "uncommitted changes only".to_owned(),
        (1, false) => "1 commit".to_owned(),
        (1, true) => "1 commit and uncommitted changes".to_owned(),
        (commits, false) => format!("{commits} commits"),
        (commits, true) => format!("{commits} commits and uncommitted changes"),
    };
    format!("In {repository}: {work}")
}

pub(crate) fn describe_file_review(floor: &str, file: &ChangedFile) -> String {
    match (&file.status, &file.review) {
        (FileChange::Untracked, _) => {
            "A new file this chat has not committed yet, compared with nothing".to_owned()
        }
        (_, ChangeReview::Net) => format!(
            "What this chat did to this file since {}, as one comparison",
            short_oid(floor)
        ),
        (_, ChangeReview::Incoming { target }) => format!(
            "What the official update brings to this file: commit {} compared with {}, \
             where the official history and this checkout meet",
            short_oid(target),
            short_oid(floor)
        ),
        (_, ChangeReview::Sequence { worktree, .. }) => {
            let mut description =
                "Each of this chat's own commits that touched this file, oldest first".to_owned();
            match worktree {
                WorktreeChange::None => {}
                WorktreeChange::Tracked => description.push_str(", then its uncommitted change"),
                WorktreeChange::Untracked => {
                    description.push_str(", then the file as its worktree holds it")
                }
            }
            description
        }
    }
}

/// Stream the comparison `command`, a helper command built on the chat's
/// tree `git`, into `output`: confined where it reads the worktree, as every
/// run of a chat's tree is.
macro_rules! write_chat_diff {
    ($git:expr, $command:expr, $output:expr $(,)?) => {{
        let git: &crate::ChatGit = $git;
        let output: &mut fs::File = $output;
        let sink = output.try_clone()?;
        finish_diff(git.streaming(
            $command,
            "capture this chat's file comparison",
            Duration::from_secs(30),
            Ok(sink),
            append_diff_chunk,
        )?)
    }};
}

/// Where one comparison reads Git: a chat's worktree, through the helper for
/// a chat's tree, or the SeedDesk checkout itself, whose working files no
/// chat writes, for an official update's incoming commits.
pub(crate) enum DiffReader {
    Chat(crate::ChatGit),
    Checkout(PathBuf),
}

impl DiffReader {
    fn chat(&self) -> Result<&crate::ChatGit> {
        match self {
            DiffReader::Chat(git) => Ok(git),
            DiffReader::Checkout(_) => {
                bail!("an official update's incoming change has no worktree to compare with")
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DiffContext {
    Hunks,
    PictureIds,
    /// The whole file, so each section holds both complete versions. The
    /// comparison window reads unchanged lines it was not shown from here,
    /// and the version a section compares, to open it on its own.
    WholeFile,
}

impl DiffContext {
    /// Returns Git diff context flags; `WholeFile` uses a line count large enough to cover any text
    /// file while keeping Git's internal arithmetic (`2 * context + hunk gap`) within a 32-bit
    /// integer.
    fn arguments(self) -> &'static [&'static str] {
        match self {
            DiffContext::Hunks => &[],
            DiffContext::PictureIds => &["--full-index"],
            DiffContext::WholeFile => &["--unified=100000000"],
        }
    }
}

fn with_context<'a>(options: &[&'a str], context: DiffContext, rest: &[&'a str]) -> Vec<&'a str> {
    options
        .iter()
        .chain(context.arguments())
        .chain(rest)
        .copied()
        .collect()
}

/// Streams the diff directly to output in review order without buffering diff text in memory;
/// `Hunks` and `WholeFile` captures emit identical sections in identical order so the viewer can
/// pair them.
fn write_changed_file_diff(
    reader: &DiffReader,
    floor: &str,
    file: &ChangedFile,
    context: DiffContext,
    output: &mut fs::File,
) -> Result<()> {
    let before = output.metadata()?.len();
    match (&file.status, &file.review) {
        (FileChange::Untracked, _) => {
            write_untracked_diff(reader.chat()?, &file.path, context, output)?
        }
        (_, ChangeReview::Net) => {
            let git = reader.chat()?;
            write_chat_diff!(
                git,
                git.tree().diff(&with_context(
                    &["--no-color", "--no-renames"],
                    context,
                    &[floor, "--", &file.path]
                )),
                output,
            )?
        }
        (_, ChangeReview::Incoming { target }) => match reader {
            DiffReader::Chat(git) => write_chat_diff!(
                git,
                git.repository().diff_tree(&with_context(
                    &["-r", "-p", "--no-color", "--no-renames"],
                    context,
                    &[floor, target, "--", &file.path],
                )),
                output,
            )?,
            DiffReader::Checkout(checkout) => write_checkout_diff(
                checkout,
                &with_context(
                    &[
                        "diff",
                        "--no-color",
                        "--no-ext-diff",
                        "--no-textconv",
                        "--no-renames",
                    ],
                    context,
                    &[floor, target, "--", &file.path],
                ),
                output,
            )?,
        },
        (
            _,
            ChangeReview::Sequence {
                commits,
                worktree: change,
            },
        ) => {
            let active: Vec<&OwnCommit> = commits
                .iter()
                .filter(|commit| {
                    !(commit.imported
                        && commit.excluded_paths.iter().any(|path| path == &file.path))
                })
                .collect();
            let mut at = 0;
            while at < active.len() {
                let together = |commit: &OwnCommit| !commit.merge || commit.imported;
                if together(active[at]) {
                    let end = at
                        + active[at..]
                            .iter()
                            .take_while(|commit| together(commit))
                            .count();
                    write_diff_batch(
                        reader.chat()?,
                        &active[at..end],
                        &file.path,
                        context,
                        output,
                    )?;
                    at = end;
                    continue;
                }
                let commit = active[at];
                at += 1;
                writeln!(
                    output,
                    "Commit {}: {}",
                    short_oid(&commit.oid),
                    commit.subject
                )?;
                let args = with_context(
                    &[
                        "--no-walk=unsorted",
                        "--no-renames",
                        "--diff-merges=remerge",
                        "-p",
                        "--no-color",
                        "--format=",
                    ],
                    context,
                    &[&commit.oid, "--", &file.path],
                );
                let git = reader.chat()?;
                write_chat_diff!(git, git.repository().log(&args), output)?;
            }
            match change {
                WorktreeChange::None => {}
                WorktreeChange::Tracked => {
                    writeln!(output, "Uncommitted change")?;
                    let git = reader.chat()?;
                    write_chat_diff!(
                        git,
                        git.tree().diff(&with_context(
                            &["--no-color", "--no-renames"],
                            context,
                            &["HEAD", "--", &file.path]
                        )),
                        output,
                    )?;
                }
                WorktreeChange::Untracked => {
                    writeln!(output, "Uncommitted: the file as the worktree holds it")?;
                    write_untracked_diff(reader.chat()?, &file.path, context, output)?;
                }
            }
        }
    }
    if output.metadata()?.len() == before {
        writeln!(
            output,
            "This file is listed as {} but has no textual difference.",
            file.status.label().to_lowercase()
        )?;
    }
    Ok(())
}

fn write_untracked_diff(
    git: &crate::ChatGit,
    path: &str,
    context: DiffContext,
    output: &mut fs::File,
) -> Result<()> {
    write_chat_diff!(
        git,
        git.tree().untracked_diff(
            path,
            &with_context(&["--no-color", "--no-renames"], context, &[])
        ),
        output,
    )
}

/// Ordinary commits and whole imports share one streaming Git invocation per
/// stdin chunk. Resolution merges still stand alone for Git's remerge
/// limitation.
fn write_diff_batch(
    git: &crate::ChatGit,
    commits: &[&OwnCommit],
    path: &str,
    context: DiffContext,
    output: &mut fs::File,
) -> Result<()> {
    let oids: Vec<&str> = commits.iter().map(|commit| commit.oid.as_str()).collect();
    for (_, input) in crate::stdin_line_batches(&oids)? {
        let mut command = git
            .repository()
            .log(&with_context(
                &[
                    "--no-walk=unsorted",
                    "--stdin",
                    "--no-renames",
                    "--diff-merges=first-parent",
                    "-p",
                    "--no-color",
                    "--abbrev=10",
                    "--format=Commit %h: %s",
                ],
                context,
                &["--", path],
            ))?
            .into_command();
        let (status, sink, stderr) = crate::streaming_command_stdout_with_input(
            &mut command,
            "capture this chat's comparison history",
            input.as_bytes(),
            Duration::from_secs(120),
            Ok(output.try_clone()?),
            append_diff_chunk,
        )?;
        sink.context("Could not retain the comparison; the changed file is unchanged")?;
        ensure!(
            status.success(),
            "Git could not capture the comparison history: {}",
            String::from_utf8_lossy(&stderr)
        );
    }
    Ok(())
}

fn append_diff_chunk(sink: &mut std::io::Result<fs::File>, chunk: &[u8]) {
    if let Ok(file) = sink {
        if let Err(error) = file.write_all(chunk) {
            *sink = Err(error);
        }
    }
}

fn write_checkout_diff(checkout: &Path, arguments: &[&str], output: &mut fs::File) -> Result<()> {
    let mut command = crate::own_repository_git(checkout)?;
    command.args(arguments);
    let sink = output.try_clone()?;
    finish_diff(crate::streaming_command_stdout(
        &mut command,
        "capture this chat's file comparison",
        Duration::from_secs(30),
        Ok(sink),
        append_diff_chunk,
    )?)
}

fn finish_diff(
    (status, sink, stderr): (std::process::ExitStatus, std::io::Result<fs::File>, Vec<u8>),
) -> Result<()> {
    sink.context("Could not retain the comparison; the changed file is unchanged")?;
    ensure!(
        matches!(status.code(), Some(0 | 1)),
        "Git could not capture the comparison: {}",
        String::from_utf8_lossy(&stderr)
    );
    Ok(())
}

/// The test-only complete read uses the production streaming writer. The
/// frontend always hands over the paged capture instead.
#[cfg(test)]
pub(crate) fn changed_file_diff(
    worktree: &Path,
    floor: &str,
    file: &ChangedFile,
) -> Result<String> {
    changed_file_diff_with(worktree, floor, file, DiffContext::Hunks)
}

#[cfg(test)]
pub(crate) fn changed_file_diff_with(
    worktree: &Path,
    floor: &str,
    file: &ChangedFile,
    context: DiffContext,
) -> Result<String> {
    use std::io::{Read, Seek};
    let mut output = tempfile::tempfile()?;
    let reader = match file.review {
        ChangeReview::Incoming { .. } => DiffReader::Checkout(worktree.to_path_buf()),
        _ => DiffReader::Chat(CardGit::for_test(worktree).into_chat()),
    };
    write_changed_file_diff(&reader, floor, file, context, &mut output)?;
    output.rewind()?;
    let mut text = String::new();
    output.read_to_string(&mut text)?;
    Ok(text)
}

/// Passes a read-only fd for the unlinked capture (and optionally the whole-file capture) over the
/// socket, decoupling the tab from Mutator's lifetime; reader closing after the first fd is an
/// expected non-error.
fn serve_diff(
    capture: fs::File,
    whole: Option<fs::File>,
    listener: std::os::unix::net::UnixListener,
    directory: tempfile::TempDir,
) -> Result<()> {
    use std::os::fd::{AsFd, AsRawFd};
    let ready = seeddesk_wait::first_ready(
        &[(listener.as_fd(), seeddesk_wait::Interest::Readable)],
        &seeddesk_wait::Once::after(crate::host_pressure::dilated(Duration::from_secs(30))),
    )?;
    ensure!(
        ready.is_some(),
        "The comparison window did not open its capture"
    );
    let (connection, _) = listener.accept()?;
    connection.set_write_timeout(Some(crate::host_pressure::dilated(Duration::from_secs(30))))?;
    // descriptor-path: in-process reopen our capture read-only before transferring the owned descriptor.
    let read_only = fs::File::open(format!("/proc/self/fd/{}", capture.as_raw_fd()))?;
    seeddesk_ui::notepad_owner::send_descriptor(&connection, read_only.as_fd())?;
    if let Some(whole) = whole {
        // descriptor-path: in-process reopen our capture read-only before transferring the owned descriptor.
        let read_only = fs::File::open(format!("/proc/self/fd/{}", whole.as_raw_fd()))?;
        let _ = seeddesk_ui::notepad_owner::send_descriptor(&connection, read_only.as_fd());
    }
    drop(directory);
    Ok(())
}

pub(crate) enum ChangedFilesOperation {
    List {
        worktree: Option<PathBuf>,
        recorded_base: String,
        base_branch: String,
        app_worktrees: Vec<super::chat_state::AppWorktreeView>,
        /// Where the chat's coordinator tree is read from, so a
        /// coordinator's card says which chat wrote each file.
        chat_store: Option<ChatStore>,
        /// The canonical repository, which holds the official commit a chat
        /// prepared for an official update would bring in before it has a
        /// worktree.
        canonical_root: PathBuf,
    },
    Diff {
        worktree: PathBuf,
        floor: String,
        file: ChangedFile,
        /// The canonical repository, whose records name the repository the
        /// chat's worktree belongs to.
        canonical_root: PathBuf,
    },
}

pub(crate) struct ChangedFilesOperationRequest {
    pub(crate) serial: u64,
    pub(crate) chat: String,
    pub(crate) operation: ChangedFilesOperation,
    /// When the window asked, so the read can say how long it waited for
    /// the worker.
    pub(crate) requested_at: super::operation_performance::BackgroundQueue,
}

pub(crate) enum ChangedFilesOperationOutput {
    List(Box<ChangedFilesPanel>),
    /// Who wrote each file of the coordinator's card the worker answered
    /// the same request with, read after the list on a thread of its own.
    Authors(super::ChangedFilesAuthors),
    Diff {
        request: crate::PagedDiffReviewRequest,
        status: FileChange,
    },
}

pub(crate) struct ChangedFilesOperationResult {
    pub(crate) serial: u64,
    pub(crate) chat: String,
    pub(crate) outcome: Result<ChangedFilesOperationOutput>,
    /// Fixed numeric observations, drained from the worker's thread-local
    /// recorder and merged by the frontend even if the card moved on.
    pub(crate) observations: Operations,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PendingChangedFilesOperationKind {
    List { visible: bool },
    Diff,
}

pub(crate) struct PendingChangedFilesOperation {
    pub(super) serial: u64,
    pub(super) chat: String,
    pub(super) kind: PendingChangedFilesOperationKind,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ChangedFilesTimings {
    pub(crate) queue: Duration,
    /// Finding whether the chat started chats whose writers the card names,
    /// in one listing of the chat store.
    pub(crate) tree: Duration,
    pub(crate) range: Duration,
    pub(crate) files: Duration,
    /// Naming who wrote each file, on a coordinator's card, read after the
    /// list was shown.
    pub(crate) authors: Option<Duration>,
}

impl ChangedFilesTimings {
    pub(crate) fn list(&self) -> Duration {
        self.queue
            .saturating_add(self.tree)
            .saturating_add(self.range)
            .saturating_add(self.files)
    }

    /// The card read's one journal line: numbers and nothing else.
    /// `elapsed_ms` is the wait for the list, and the phases after it say
    /// where that wait went; `authors_ms` follows on a coordinator's card.
    pub(crate) fn journal_line(&self) -> String {
        let mut line = format!(
            "mutator_changed_files_read elapsed_ms={} queue_ms={} tree_ms={} range_ms={} files_ms={}",
            self.list().as_millis(),
            self.queue.as_millis(),
            self.tree.as_millis(),
            self.range.as_millis(),
            self.files.as_millis(),
        );
        if let Some(authors) = self.authors {
            line.push_str(&format!(" authors_ms={}", authors.as_millis()));
        }
        line.push('\n');
        line
    }
}

pub(crate) struct ChangedFilesRead {
    pub(crate) panel: ChangedFilesPanel,
    pub(crate) timings: ChangedFilesTimings,
    pub(crate) authors: Option<super::change_authors::PendingAuthors>,
}

/// Reads SeedDesk then asset-repo worktree changes; for coordinators, defers author attribution
/// (`change_authors.rs`) to `PendingAuthors::read` so the file list renders immediately.
pub(crate) fn read_changed_files(
    chat: String,
    canonical_root: &Path,
    worktree: Option<&Path>,
    recorded_base: &str,
    base_branch: &str,
    app_worktrees: &[super::chat_state::AppWorktreeView],
    store: Option<&ChatStore>,
) -> Result<ChangedFilesRead> {
    let mut against = Vec::new();
    let mut timings = ChangedFilesTimings::default();
    let finding = seeddesk_core::clock::measurement();
    let mut authors = super::change_authors::AuthorsReading::start(store, &chat);
    timings.tree = seeddesk_core::clock::measured_since(finding);
    let mut panel = ChangedFilesPanel {
        loading: false,
        ..ChangedFilesPanel::loading(chat)
    };
    let count = |timings: &mut ChangedFilesTimings, work: &ChatWork| {
        timings.range = timings.range.saturating_add(work.timings.range);
        timings.files = timings.files.saturating_add(work.timings.files);
    };
    if let Some(worktree) = worktree {
        let git = CardGit::open(&chat_common_directory(canonical_root, None)?, worktree)?;
        let work = chat_work_with(&git, recorded_base, base_branch)?;
        count(&mut timings, &work);
        against.push(describe_chat_work(
            &work.floor,
            work.commits.len(),
            work.uncommitted,
        ));
        panel.floor = work.floor.clone();
        panel.commits = work.commits.len();
        panel.files = work.files.clone();
        authors.add(None, git, work);
    }
    for app in app_worktrees {
        let work = chat_common_directory(canonical_root, Some(&app.repository))
            .and_then(|common| CardGit::open(&common, &app.path))
            .and_then(|git| {
                let work = chat_work_with(&git, &app.base_oid, &app.base_branch)?;
                Ok((git, work))
            })
            .with_context(|| format!("read this chat's work in {}", app.repository))?;
        let (git, work) = work;
        count(&mut timings, &work);
        against.push(describe_app_work(
            &app.repository,
            work.commits.len(),
            work.uncommitted,
        ));
        panel.commits = panel.commits.saturating_add(work.commits.len());
        panel
            .files
            .extend(work.files.iter().map(|file| ChangedFile {
                repository: Some(app.repository.clone()),
                ..file.clone()
            }));
        panel.repositories.push(ChangedFilesRepository {
            name: app.repository.clone(),
            worktree: app.path.clone(),
            floor: work.floor.clone(),
        });
        authors.add(Some(&app.repository), git, work);
    }
    panel.against = against.join(" · ");
    panel.authors = authors.shown();
    Ok(ChangedFilesRead {
        panel,
        timings,
        authors: authors.into_pending(),
    })
}

/// Builds the card for a chat with no worktree: shows incoming official update changes pre-fetched
/// into canonical before Send runs anything, or an empty no-worktree card.
pub(crate) fn read_changes_without_worktree(
    chat: String,
    canonical_root: &Path,
    store: Option<&ChatStore>,
) -> Result<ChangedFilesPanel> {
    let record = match store {
        Some(store) => store.read_chat_scripted_turn(&chat)?,
        None => None,
    };
    let Some(record) = record.filter(|record| {
        record.program == crate::ScriptedTurnProgram::OfficialUpdate && !record.finished
    }) else {
        return Ok(ChangedFilesPanel::no_worktree(chat));
    };
    let target = record
        .upstream_commit
        .as_deref()
        .context("this official update names no exact commit")?;
    incoming_official_update(chat, canonical_root, &record.base_oid, target)
}

pub(crate) fn incoming_official_update(
    chat: String,
    repository: &Path,
    base: &str,
    target: &str,
) -> Result<ChangedFilesPanel> {
    ensure!(
        is_full_oid(target) && is_full_oid(base),
        "this official update names no exact commit"
    );
    ensure!(
        commit_exists(repository, target)?,
        "official commit {} is no longer in this repository. Check for official updates again in \
         Settings → Network activity, then prepare a new update chat",
        short_oid(target)
    );
    ensure!(
        commit_exists(repository, base)?,
        "the commit this update chat was prepared at, {}, is no longer in this repository",
        short_oid(base)
    );
    let floor = checkout_git_stdout(
        repository,
        &["merge-base", base, target],
        "find where the official history and this checkout meet",
    )?
    .trim()
    .to_owned();
    let range = format!("{base}..{target}");
    let commits = checkout_git_stdout(
        repository,
        &["rev-list", "--count", &range],
        "count the official commits this checkout lacks",
    )?
    .trim()
    .parse::<usize>()
    .context("read how many official commits this checkout lacks")?;
    let statuses = name_status_changes(&crate::checkout_git_streaming_stdout(
        repository,
        &[
            "diff",
            "--no-renames",
            "--name-status",
            "-z",
            &floor,
            target,
            "--",
        ],
        "list the paths the official update changes",
    )?);
    let mut lines = numstat_lines(&crate::checkout_git_streaming_stdout(
        repository,
        &[
            "diff",
            "--no-renames",
            "--numstat",
            "-z",
            &floor,
            target,
            "--",
        ],
        "count the lines the official update changes",
    )?);
    let files = statuses
        .into_iter()
        .map(|(path, status)| ChangedFile {
            lines: lines.remove(&path).flatten(),
            path,
            repository: None,
            status,
            review: ChangeReview::Incoming {
                target: target.to_owned(),
            },
        })
        .collect();
    let noun = if commits == 1 { "commit" } else { "commits" };
    Ok(ChangedFilesPanel {
        against: format!(
            "Nothing from this official update has run; pressing Send runs it. \
             {commits} official {noun} up to {}, compared with {}",
            short_oid(target),
            short_oid(&floor)
        ),
        floor,
        commits,
        files,
        source: Some(repository.to_path_buf()),
        loading: false,
        ..ChangedFilesPanel::loading(chat)
    })
}

#[cfg(test)]
pub(crate) fn load_changed_files_panel(
    chat: String,
    canonical_root: &Path,
    worktree: Option<&Path>,
    recorded_base: &str,
    base_branch: &str,
    app_worktrees: &[super::chat_state::AppWorktreeView],
    store: Option<&ChatStore>,
) -> Result<ChangedFilesPanel> {
    let read = read_changed_files(
        chat,
        canonical_root,
        worktree,
        recorded_base,
        base_branch,
        app_worktrees,
        store,
    )?;
    let mut panel = read.panel;
    if let Some(pending) = read.authors {
        panel.authors = Some(pending.read());
    }
    Ok(panel)
}

fn picture_path(path: &str) -> bool {
    Path::new(path)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "jpe" | "jfif" | "webp" | "gif" | "bmp" | "dib" | "ico"
            )
        })
}

struct PictureChange {
    heading: String,
    before: String,
    after: String,
    working: bool,
}

// Use the actual pair Git chose (including merge resolution), not an
// inferred parent. Never mix text sections with a partial picture history.
fn picture_changes(capture: &mut fs::File, working: bool) -> Result<Vec<PictureChange>> {
    use std::io::{BufRead, BufReader, Read, Seek};
    capture.rewind()?;
    let mut input = BufReader::new(capture);
    let mut heading = String::new();
    let mut working = working;
    let mut changes = Vec::new();
    let mut ids = None;
    let mut section = false;
    loop {
        let mut line = Vec::new();
        if Read::by_ref(&mut input)
            .take(4096)
            .read_until(b'\n', &mut line)?
            == 0
        {
            break;
        }
        if !line.ends_with(b"\n") {
            input.skip_until(b'\n')?;
        }
        let line = String::from_utf8_lossy(&line);
        if line.starts_with("Commit ") || line.starts_with("Uncommitted") {
            working = line.starts_with("Uncommitted");
            heading = line.trim_end().to_owned();
        } else if line.starts_with("diff --git ") {
            if section {
                return Ok(Vec::new());
            }
            section = true;
        } else if let Some(index) = line.strip_prefix("index ") {
            ids = index
                .split_whitespace()
                .next()
                .and_then(|pair| pair.split_once(".."))
                .filter(|(a, b)| {
                    [a, b].iter().all(|id| {
                        matches!(id.len(), 40 | 64) && id.bytes().all(|b| b.is_ascii_hexdigit())
                    })
                })
                .map(|(a, b)| (a.to_owned(), b.to_owned()));
        } else if line.starts_with("Binary files ") && section {
            let Some((before, after)) = ids.take() else {
                return Ok(Vec::new());
            };
            changes.push(PictureChange {
                heading: heading.clone(),
                before,
                after,
                working,
            });
            section = false;
        } else if line.starts_with("@@") {
            return Ok(Vec::new());
        }
    }
    if section {
        changes.clear();
    }
    Ok(changes)
}

// The ordinary patch remains readable by older viewers. For a binary
// picture the second descriptor carries framed pairs instead of text context.
fn capture_pictures(
    reader: &DiffReader,
    worktree: &Path,
    file: &ChangedFile,
    capture: &mut fs::File,
    output: &mut fs::File,
) -> Result<bool> {
    use std::io::{Read, Seek, SeekFrom};
    let changes = picture_changes(
        capture,
        matches!(file.review, ChangeReview::Net) || file.status == FileChange::Untracked,
    )?;
    if changes.is_empty() {
        return Ok(false);
    }
    output.write_all(b"SDPIC001")?;
    for change in changes {
        output.write_all(&(change.heading.len() as u64).to_le_bytes())?;
        output.write_all(change.heading.as_bytes())?;
        for (id, disk) in [(&change.before, false), (&change.after, change.working)] {
            let start = output.stream_position()?;
            output.write_all(&u64::MAX.to_le_bytes())?;
            if id.bytes().all(|b| b == b'0') {
                continue;
            }
            if disk {
                let (input, len) =
                    seeddesk_core::beneath::open_regular_file(worktree, Path::new(&file.path))?;
                let read = std::io::copy(&mut input.take(len), output)?;
                ensure!(read == len, "The picture changed while being read.");
            } else {
                match reader {
                    DiffReader::Chat(git) => {
                        write_chat_diff!(git, git.repository().cat_file(&["blob", id]), output)?
                    }
                    DiffReader::Checkout(root) => {
                        write_checkout_diff(root, &["cat-file", "blob", id], output)?
                    }
                }
            }
            let end = output.stream_position()?;
            output.seek(SeekFrom::Start(start))?;
            output.write_all(&(end - start - 8).to_le_bytes())?;
            output.seek(SeekFrom::Start(end))?;
        }
    }
    Ok(true)
}

fn diff_output(
    canonical_root: &Path,
    worktree: &Path,
    floor: &str,
    file: ChangedFile,
) -> Result<ChangedFilesOperationOutput> {
    let reader = match file.review {
        ChangeReview::Incoming { .. } => DiffReader::Checkout(worktree.to_path_buf()),
        _ => DiffReader::Chat(crate::ChatGit::open_for_reading(
            &chat_common_directory(canonical_root, file.repository.as_deref())?,
            worktree,
        )?),
    };
    let status = file.status;
    let against = describe_file_review(floor, &file);
    // Places temp captures on the worktree filesystem (or canonical's `.git` dir for incoming
    // updates) rather than potentially RAM-backed `/tmp`.
    let directory = match file.review {
        ChangeReview::Incoming { .. } => PathBuf::from(
            checkout_git_stdout(
                worktree,
                &["rev-parse", "--absolute-git-dir"],
                "find where to keep the comparison",
            )?
            .trim(),
        ),
        _ => worktree.to_path_buf(),
    };
    let mut capture =
        tempfile::tempfile_in(&directory).context("Create the temporary comparison capture")?;
    let picture = picture_path(&file.path);
    let context = if picture {
        DiffContext::PictureIds
    } else {
        DiffContext::Hunks
    };
    write_changed_file_diff(&reader, floor, &file, context, &mut capture)?;
    // The same comparison with the whole file around each change, which the
    // window reads only when the person asks for more of the file. Without
    // it the window still shows the changes, so its failure costs only that.
    let whole = tempfile::tempfile_in(&directory)
        .context("Create the temporary whole-file capture")
        .and_then(|mut whole| {
            if !picture || !capture_pictures(&reader, worktree, &file, &mut capture, &mut whole)? {
                write_changed_file_diff(&reader, floor, &file, DiffContext::WholeFile, &mut whole)?;
            }
            Ok(whole)
        })
        .map_err(|error| {
            let _ = diagnostic_line(format!(
                "mutator_diff_whole_file_capture_failed error={error:#}\n"
            ));
        })
        .ok();
    let runtime =
        std::env::var_os("XDG_RUNTIME_DIR").context("The session has no runtime directory")?;
    let runtime = Path::new(&runtime);
    let (directory, listener) = super::auxiliary::notepad_review_listener(runtime)?;
    let diff_socket = directory
        .path()
        .join("item.sock")
        .strip_prefix(runtime)?
        .to_owned();
    thread::Builder::new()
        .name("mutator-diff-pages".into())
        .spawn(move || {
            if let Err(error) = serve_diff(capture, whole, listener, directory) {
                let _ = diagnostic_line(format!(
                    "mutator_diff_page_transfer_failed error={error:#}\n"
                ));
            }
        })
        .context("Start the comparison page reader")?;
    Ok(ChangedFilesOperationOutput::Diff {
        request: crate::PagedDiffReviewRequest {
            path: file.label(),
            against,
            diff_socket,
        },
        status,
    })
}

fn caught<T>(work: impl FnOnce() -> Result<T>) -> Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).unwrap_or_else(|payload| {
        Err(anyhow::anyhow!(
            "changed-files operation panicked: {}",
            mutator_panic_detail(payload.as_ref())
        ))
    })
}

#[cfg(test)]
pub(crate) fn read_changed_files_authors(
    pending: super::change_authors::PendingAuthors,
) -> (super::ChangedFilesAuthors, Duration) {
    read_changed_files_authors_if(
        pending,
        Arc::new(std::sync::atomic::AtomicBool::new(true)),
        &mut super::change_authors::ProvenanceCache::default(),
    )
    .unwrap()
}

fn read_changed_files_authors_if(
    pending: super::change_authors::PendingAuthors,
    wanted: Arc<std::sync::atomic::AtomicBool>,
    cache: &mut super::change_authors::ProvenanceCache,
) -> Option<(super::ChangedFilesAuthors, Duration)> {
    let _span = super::operation_performance::background_span(Operation::ChangedFilesAuthors);
    let started = seeddesk_core::clock::measurement();
    let authors =
        caught(|| Ok(pending.read_if_cached(wanted.clone(), cache))).unwrap_or_else(|error| {
            Some(super::ChangedFilesAuthors::Unavailable(format!(
                "{error:#}"
            )))
        });
    authors
        .filter(|_| wanted.load(std::sync::atomic::Ordering::Acquire))
        .map(|authors| (authors, seeddesk_core::clock::measured_since(started)))
}

pub(super) struct AuthorsJob {
    pub(super) serial: u64,
    chat: String,
    pending: super::change_authors::PendingAuthors,
    timings: ChangedFilesTimings,
    wanted: Arc<std::sync::atomic::AtomicBool>,
}

impl AuthorsJob {
    #[cfg(test)]
    pub(super) fn run(self) -> Option<ChangedFilesOperationResult> {
        self.run_with_cache(&mut super::change_authors::ProvenanceCache::default())
    }

    fn run_with_cache(
        self,
        cache: &mut super::change_authors::ProvenanceCache,
    ) -> Option<ChangedFilesOperationResult> {
        let (authors, elapsed) = read_changed_files_authors_if(self.pending, self.wanted, cache)?;
        let mut timings = self.timings;
        timings.authors = Some(elapsed);
        let _ = diagnostic_line(timings.journal_line());
        Some(ChangedFilesOperationResult {
            serial: self.serial,
            chat: self.chat,
            outcome: Ok(ChangedFilesOperationOutput::Authors(authors)),
            observations: super::operation_performance::take(),
        })
    }
}

struct AuthorsQueueState {
    interested: Option<(String, u64, Arc<std::sync::atomic::AtomicBool>)>,
    pending: Option<AuthorsJob>,
    senders: usize,
    completed: Option<ChangedFilesOperationResult>,
    cache: Option<super::change_authors::ProvenanceCache>,
}

struct AuthorsQueue {
    state: Mutex<AuthorsQueueState>,
    available: std::sync::Condvar,
}

/// One active read and one replaceable snapshot. The UI and the list worker
/// hold senders; dropping both disconnects the worker and cancels its read.
pub(super) struct AuthorsWorker(Arc<AuthorsQueue>);

impl Clone for AuthorsWorker {
    fn clone(&self) -> Self {
        self.0.state.lock().unwrap().senders += 1;
        Self(self.0.clone())
    }
}

impl Drop for AuthorsWorker {
    fn drop(&mut self) {
        let mut state = self.0.state.lock().unwrap();
        state.senders -= 1;
        if state.senders == 0 {
            Self::clear_locked(&mut state);
            self.0.available.notify_all();
        }
    }
}

impl AuthorsWorker {
    pub(super) fn new() -> Self {
        Self(Arc::new(AuthorsQueue {
            state: Mutex::new(AuthorsQueueState {
                interested: None,
                pending: None,
                senders: 1,
                completed: None,
                cache: None,
            }),
            available: std::sync::Condvar::new(),
        }))
    }

    fn clear_locked(state: &mut AuthorsQueueState) {
        if let Some((_, _, wanted)) = state.interested.take() {
            wanted.store(false, std::sync::atomic::Ordering::Release);
        }
        state.pending = None;
        state.completed = None;
        state.cache = None;
    }

    pub(super) fn want(&self, chat: &str, serial: u64) {
        let mut state = self.0.state.lock().unwrap();
        if state
            .interested
            .as_ref()
            .is_some_and(|(old_chat, old_serial, _)| old_chat == chat && *old_serial == serial)
        {
            return;
        }
        let same_chat = state
            .interested
            .as_ref()
            .is_some_and(|(previous, _, _)| previous == chat);
        let cache = if same_chat { state.cache.take() } else { None };
        Self::clear_locked(&mut state);
        state.cache = cache;
        state.interested = Some((
            chat.to_owned(),
            serial,
            Arc::new(std::sync::atomic::AtomicBool::new(true)),
        ));
    }

    pub(super) fn clear(&self) {
        Self::clear_locked(&mut self.0.state.lock().unwrap());
    }

    pub(super) fn submit(
        &self,
        serial: u64,
        chat: String,
        pending: super::change_authors::PendingAuthors,
        timings: ChangedFilesTimings,
    ) {
        let mut state = self.0.state.lock().unwrap();
        let Some((interested_chat, interested_serial, wanted)) = &state.interested else {
            return;
        };
        if *interested_chat != chat || *interested_serial != serial {
            return;
        }
        let wanted = wanted.clone();
        state.pending = Some(AuthorsJob {
            serial,
            chat,
            pending,
            timings,
            wanted,
        });
        self.0.available.notify_one();
    }

    #[cfg(test)]
    pub(super) fn take_next(&self) -> Option<AuthorsJob> {
        self.0.state.lock().unwrap().pending.take()
    }

    pub(super) fn take_result(&self) -> Option<ChangedFilesOperationResult> {
        self.0.state.lock().unwrap().completed.take()
    }

    fn publish(
        queue: &AuthorsQueue,
        result: ChangedFilesOperationResult,
        cache: super::change_authors::ProvenanceCache,
    ) {
        let mut state = queue.state.lock().unwrap();
        if state
            .interested
            .as_ref()
            .is_some_and(|(chat, serial, _)| *chat == result.chat && *serial == result.serial)
        {
            state.cache = Some(cache);
            state.completed = Some(result);
        }
    }

    #[cfg(test)]
    pub(super) fn publish_result(&self, result: ChangedFilesOperationResult) {
        let cache = self
            .0
            .state
            .lock()
            .unwrap()
            .cache
            .take()
            .unwrap_or_default();
        Self::publish(&self.0, result, cache);
    }

    #[cfg(test)]
    pub(super) fn executor(&self) -> impl Fn() -> (Option<AuthorsJob>, bool) {
        let queue = self.0.clone();
        move || {
            let mut state = queue.state.lock().unwrap();
            (state.pending.take(), state.senders != 0)
        }
    }

    pub(super) fn spawn(&self) -> Result<()> {
        let queue = self.0.clone();
        thread::Builder::new()
            .name("mutator-change-authors".to_owned())
            .spawn(move || loop {
                let next = {
                    let mut state = queue.state.lock().unwrap();
                    while state.pending.is_none() && state.senders != 0 {
                        state = queue.available.wait(state).unwrap();
                    }
                    state.pending.take()
                };
                let Some(job) = next else {
                    break;
                };
                let mut cache = queue.state.lock().unwrap().cache.take().unwrap_or_default();
                if let Some(result) = job.run_with_cache(&mut cache) {
                    Self::publish(&queue, result, cache);
                }
            })
            .map(|_| ())
            .context("start changed-files authorship worker")
    }
}

#[cfg(test)]
pub(crate) fn spawn_changed_files_operation_worker(
    requests: Receiver<ChangedFilesOperationRequest>,
    results: SyncSender<ChangedFilesOperationResult>,
) -> Result<()> {
    let authors = AuthorsWorker::new();
    authors.spawn()?;
    spawn_changed_files_operation_worker_with_authors(requests, results, authors)
}

pub(super) fn spawn_changed_files_operation_worker_with_authors(
    requests: Receiver<ChangedFilesOperationRequest>,
    results: SyncSender<ChangedFilesOperationResult>,
    authors_worker: AuthorsWorker,
) -> Result<()> {
    thread::Builder::new()
        .name("mutator-changed-files".to_owned())
        .spawn(move || {
            while let Ok(request) = requests.recv() {
                #[cfg(feature = "fault-injection")]
                hold_slow_mutator_observation();
                let ChangedFilesOperationRequest {
                    serial,
                    chat,
                    operation,
                    requested_at,
                } = request;
                // Who wrote what on a coordinator's card is read once its
                // list was sent, so its answer can never overtake the list.
                let mut then_authors = None;
                let outcome = match operation {
                    ChangedFilesOperation::List {
                        worktree: None,
                        app_worktrees,
                        chat_store,
                        canonical_root,
                        ..
                    } if app_worktrees.is_empty() => {
                        requested_at.finish(Operation::ChangedFilesQueue);
                        caught(|| {
                            read_changes_without_worktree(
                                chat.clone(),
                                &canonical_root,
                                chat_store.as_ref(),
                            )
                        })
                        .map(|panel| ChangedFilesOperationOutput::List(Box::new(panel)))
                    }
                    ChangedFilesOperation::List {
                        worktree,
                        recorded_base,
                        base_branch,
                        app_worktrees,
                        chat_store,
                        canonical_root,
                    } => {
                        let queue = requested_at.finish(Operation::ChangedFilesQueue);
                        caught(|| {
                            read_changed_files(
                                chat.clone(),
                                &canonical_root,
                                worktree.as_deref(),
                                &recorded_base,
                                &base_branch,
                                &app_worktrees,
                                chat_store.as_ref(),
                            )
                        })
                        .map(|read| {
                            let ChangedFilesRead {
                                mut panel,
                                mut timings,
                                authors,
                            } = read;
                            timings.queue = queue;
                            match authors {
                                Some(pending) => {
                                    panel.authors = Some(super::ChangedFilesAuthors::Reading {
                                        request: serial,
                                    });
                                    then_authors = Some((pending, timings));
                                }
                                None => {
                                    let _ = diagnostic_line(timings.journal_line());
                                }
                            }
                            ChangedFilesOperationOutput::List(Box::new(panel))
                        })
                    }
                    ChangedFilesOperation::Diff {
                        worktree,
                        floor,
                        file,
                        canonical_root,
                    } => caught(|| diff_output(&canonical_root, &worktree, &floor, file)),
                };
                if results
                    .send(ChangedFilesOperationResult {
                        serial,
                        chat: chat.clone(),
                        outcome,
                        observations: super::operation_performance::take(),
                    })
                    .is_err()
                {
                    break;
                }
                if let Some((pending, timings)) = then_authors {
                    authors_worker.submit(serial, chat, pending, timings);
                }
            }
        })
        .map(|_| ())
        .context("start changed-files operation worker")
}

#[cfg(test)]
mod diff_page_tests {
    use super::*;
    use std::io::{Read, Write};

    #[test]
    fn picture_capture_preserves_both_git_versions_and_the_worktree_in_order() {
        use crate::tests_prelude::{run_git, test_repository};
        use std::io::Seek;
        let (temp, main) = test_repository();
        run_git(&main, &["checkout", "-q", "--detach"]);
        let repo = temp.path().join("linked");
        run_git(
            &main,
            &["worktree", "add", "-q", repo.to_str().unwrap(), "main"],
        );
        let path = repo.join("art.png");
        for bytes in [b"first\0", b"other\0"] {
            seeddesk_atomic_file::write(&path, bytes).unwrap();
            run_git(&repo, &["add", "art.png"]);
            run_git(&repo, &["commit", "-q", "-m", "picture"]);
        }
        seeddesk_atomic_file::write(&path, b"final\0").unwrap();
        let base = crate::tests_prelude::test_git_stdout(&repo, &["rev-parse", "HEAD^"]).unwrap();
        let base = base.trim();
        let work = chat_work(&repo, base, "main").unwrap();
        let file = ChangedFile {
            review: ChangeReview::Sequence {
                commits: work.commits,
                worktree: WorktreeChange::Tracked,
            },
            ..work
                .files
                .into_iter()
                .find(|f| f.path == "art.png")
                .unwrap()
        };
        let reader = DiffReader::Chat(CardGit::for_test(&repo).into_chat());
        let mut patch = tempfile::tempfile().unwrap();
        write_changed_file_diff(&reader, base, &file, DiffContext::PictureIds, &mut patch).unwrap();
        let mut output = tempfile::tempfile().unwrap();
        assert!(capture_pictures(&reader, &repo, &file, &mut patch, &mut output).unwrap());
        output.rewind().unwrap();
        let mut bytes = Vec::new();
        output.read_to_end(&mut bytes).unwrap();
        let mut at = 8;
        for (a, b) in [(b"first\0", b"other\0"), (b"other\0", b"final\0")] {
            let heading = u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap()) as usize;
            at += 8 + heading;
            for image in [a, b] {
                assert_eq!(bytes[at..at + 8], 6u64.to_le_bytes());
                assert_eq!(&bytes[at + 8..at + 14], image);
                at += 14;
            }
        }
        assert_eq!(at, bytes.len());
    }

    #[test]
    fn picture_capture_keeps_the_untracked_bytes_even_if_the_path_changes() {
        use std::io::Seek;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.PNG");
        let bytes = b"\x89PNG\r\n\x1a\n\0first";
        seeddesk_atomic_file::write(&path, bytes).unwrap();
        let mut patch = tempfile::tempfile().unwrap();
        writeln!(patch,"diff --git a/x.PNG b/x.PNG\nnew file mode 100644\nindex {}..{}\nBinary files /dev/null and b/x.PNG differ", "0".repeat(40), "a".repeat(40)).unwrap();
        let mut pairs = tempfile::tempfile().unwrap();
        let file = ChangedFile {
            path: "x.PNG".into(),
            repository: None,
            status: FileChange::Untracked,
            lines: None,
            review: ChangeReview::Net,
        };
        assert!(picture_path(&file.path));
        assert!(capture_pictures(
            &DiffReader::Checkout(dir.path().to_owned()),
            dir.path(),
            &file,
            &mut patch,
            &mut pairs
        )
        .unwrap());
        seeddesk_atomic_file::write(path, b"replaced").unwrap();
        pairs.rewind().unwrap();
        let mut data = Vec::new();
        pairs.read_to_end(&mut data).unwrap();
        assert_eq!(
            data,
            [
                b"SDPIC001".as_slice(),
                &0_u64.to_le_bytes(),
                &u64::MAX.to_le_bytes(),
                &(bytes.len() as u64).to_le_bytes(),
                bytes
            ]
            .concat()
        );
    }

    #[test]
    fn frozen_capture_is_read_only_and_outlives_the_sender() {
        use std::os::unix::net::{UnixListener, UnixStream};
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("capture");
        let listener = UnixListener::bind(&socket).unwrap();
        let mut capture = tempfile::tempfile().unwrap();
        let text = format!(
            "+{}é\nBinary files old and new differ\n",
            "a".repeat(256 * 1024)
        );
        capture.write_all(text.as_bytes()).unwrap();
        let mut whole = tempfile::tempfile().unwrap();
        whole.write_all(b"the whole file\n").unwrap();
        let server =
            thread::spawn(move || serve_diff(capture, Some(whole), listener, directory).unwrap());
        let client = UnixStream::connect(&socket).unwrap();
        let mut file =
            fs::File::from(seeddesk_ui::notepad_owner::receive_descriptor(&client).unwrap());
        let mut whole =
            fs::File::from(seeddesk_ui::notepad_owner::receive_descriptor(&client).unwrap());
        server.join().unwrap();
        assert!(!socket.exists());
        assert!(file.write_all(b"change frozen bytes").is_err());
        assert!(whole.write_all(b"change frozen bytes").is_err());
        let mut actual = String::new();
        file.read_to_string(&mut actual).unwrap();
        assert_eq!(actual, text);
        actual.clear();
        whole.read_to_string(&mut actual).unwrap();
        assert_eq!(actual, "the whole file\n");
    }

    #[test]
    fn a_reader_taking_one_capture_leaves_the_sender_successful() {
        use std::os::unix::net::{UnixListener, UnixStream};
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("capture");
        let listener = UnixListener::bind(&socket).unwrap();
        let capture = tempfile::tempfile().unwrap();
        let whole = tempfile::tempfile().unwrap();
        let server = thread::spawn(move || serve_diff(capture, Some(whole), listener, directory));
        let client = UnixStream::connect(&socket).unwrap();
        seeddesk_ui::notepad_owner::receive_descriptor(&client).unwrap();
        drop(client);
        server.join().unwrap().unwrap();
    }

    #[test]
    fn raw_and_numstat_parser_handles_mixed_changes_binary_clean_and_special_names() {
        let a = "a".repeat(40);
        let b = "b".repeat(40);
        let output = format!(
            "{a}\0\n\
             :000000 100644 0000000 d5f7fc3 A\0:weird\tname.txt\0\
             :100644 100644 a903574 d6db588 M\0bin.dat\0\
             :100644 000000 340e716 0000000 D\0del.txt\0\
             :100644 120000 340e716 1de5659 T\0type.txt\0\
             1\t0\t:weird\tname.txt\0\
             -\t-\tbin.dat\0\
             0\t5\tdel.txt\0\
             1\t5\ttype.txt\0\
             {b}\0"
        );
        let (statuses, counts) = own_commit_raw_and_numstat(&output);
        assert_eq!(
            statuses,
            BTreeMap::from([
                (
                    a.clone(),
                    vec![
                        (":weird\tname.txt".to_owned(), FileChange::Added),
                        ("bin.dat".to_owned(), FileChange::Modified),
                        ("del.txt".to_owned(), FileChange::Deleted),
                        ("type.txt".to_owned(), FileChange::Modified),
                    ]
                ),
                (b.clone(), Vec::new()),
            ])
        );
        assert_eq!(
            counts,
            BTreeMap::from([
                (
                    a,
                    BTreeMap::from([
                        (
                            ":weird\tname.txt".to_owned(),
                            Some(ChangedLines {
                                added: 1,
                                removed: 0
                            })
                        ),
                        ("bin.dat".to_owned(), None),
                        (
                            "del.txt".to_owned(),
                            Some(ChangedLines {
                                added: 0,
                                removed: 5
                            })
                        ),
                        (
                            "type.txt".to_owned(),
                            Some(ChangedLines {
                                added: 1,
                                removed: 5
                            })
                        ),
                    ])
                ),
                (b, BTreeMap::new()),
            ])
        );
    }

    #[test]
    fn single_literal_pathspec_batch_prefixes_literals_and_falls_back_above_limit() {
        assert_eq!(single_literal_pathspec_batch(&[]), Some(Vec::new()));
        let ordinary = single_literal_pathspec_batch(&["a*b.txt", ":(exclude)c.txt"]);
        assert_eq!(
            ordinary,
            Some(vec![
                ":(literal)a*b.txt".to_owned(),
                ":(literal):(exclude)c.txt".to_owned()
            ])
        );
        let long_paths: Vec<String> = (0..100)
            .map(|i| format!("dir_{i:03}/{}", "x".repeat(1000)))
            .collect();
        let refs: Vec<&str> = long_paths.iter().map(String::as_str).collect();
        assert_eq!(single_literal_pathspec_batch(&refs), None);
    }

    #[test]
    fn reflog_facts_at_streams_regular_files_and_rejects_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let a = "a".repeat(40);
        let b = "b".repeat(40);
        let c = "c".repeat(40);
        let zero = "0".repeat(40);
        let reflog = dir.path().join("chat");
        let mut body = format!("{zero} {a} U <u@x> 1 +0000\tbranch: Created from {a}\n");
        for i in 0..200 {
            body.push_str(&format!("{a} {b} U <u@x> {i} +0000\tcommit: step {i}\n"));
        }
        body.push_str(&format!(
            "{b} {c} U <u@x> 300 +0000\tmerge main: Fast-forward\r\n"
        ));
        seeddesk_atomic_file::write(&reflog, &body).unwrap();
        let facts = reflog_facts_at(&reflog).unwrap();
        assert_eq!(facts.created_from.as_deref(), Some(a.as_str()));
        assert_eq!(
            facts.fast_forwards.get(&c).map(String::as_str),
            Some(b.as_str())
        );

        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&reflog, &link).unwrap();
        assert!(reflog_facts_at(&link).is_err());
    }
}
