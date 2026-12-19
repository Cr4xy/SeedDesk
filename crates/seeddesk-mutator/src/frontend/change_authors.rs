//! Who wrote each path on a coordinator's Changes card.
//!
//! A coordinator's range holds the work of every chat below it
//! (`crate::coordination`), merged into its branch on the way up, so its card
//! alone cannot say which chat, on which model, wrote a file. This reads it
//! from Git and the chat store, never from anything an agent said:
//!
//! - the tree is the coordinators' records of the chats they started
//!   (`store/children.rs`), and each chat's number and model are its
//!   transcript's identity line;
//! - a chat's own commits are the first-parent line of its branch
//!   (`mutator/<identity>/chat-N`) down to the commit it started on, read the
//!   way the card reads the coordinator's own line, followed down from its
//!   branch and from the commits it reported and its coordinator found
//!   integrated;
//! - a commit belongs to the deepest chat whose own line holds it, so a
//!   child's commits a coordinator fast-forwarded onto its own line stay the
//!   child's;
//! - a merge's own conflict resolution belongs to the chat that made it, and
//!   what the coordinator's worktree holds uncommitted to the coordinator.
//!
//! A path under the gate (`scripts/`) or the VM harness (`tests/vm/`) that a
//! model other than a Flagship model wrote is flagged. Trust is read where
//! the merge manager reads it for its repairs,
//! [`seeddesk_workflow::merge_manager_protocol::RepairModel::is_flagship`],
//! and a chat answered by several models is trusted with nothing, because
//! its line does not say which of them wrote what.

use super::changed_files::{
    is_full_oid, merge_resolution_paths_checked, own_line, reflog_facts_at, BranchHistoryFacts,
    CardGit, ChatWork, OwnCommit,
};
use super::*;
use crate::{ChatLogHeader, MAX_DURABLE_OUTBOX_ITEM_BYTES};

/// Model attribution is informational; ambiguous history never carries trust.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WriterProvenance {
    Single(AgentModel),
    SeveralModels,
    Unknown,
}

#[derive(Default)]
pub(super) struct ProvenanceCache {
    entries: BTreeMap<PathBuf, ProvenanceEntry>,
}
struct ProvenanceEntry {
    device: u64,
    inode: u64,
    length: u64,
    cursor: u64,
    header: Option<ChatLogHeader>,
    current: Option<ChatAgent>,
    input: bool,
    several: bool,
    unknown: bool,
}
impl ProvenanceEntry {
    fn fold(&mut self, record: &TranscriptRecord, path: &Path) {
        if self.unknown {
            return;
        }
        if self.header.is_none() {
            match crate::parse_chat_log_header(record, path) {
                Ok(header) => {
                    self.current = Some(header.agent);
                    self.several = header.agent == ChatAgent::Mixed;
                    self.header = Some(header);
                }
                Err(_) => self.unknown = true,
            }
            return;
        }
        match record {
            TranscriptRecord::Created { .. } => self.unknown = true,
            TranscriptRecord::User { .. } | TranscriptRecord::Instruction { .. } => {
                self.input = true
            }
            TranscriptRecord::Retargeted { item, from, to } => {
                if self.input
                    || self.current != Some(*from)
                    || from == to
                    || generated_host_command_item_prefix(item).is_none()
                    || item.len() > MAX_DURABLE_OUTBOX_ITEM_BYTES
                {
                    self.unknown = true;
                } else {
                    self.current = Some(*to);
                    self.several = *to == ChatAgent::Mixed;
                }
            }
            TranscriptRecord::Mixed { from } => {
                if self.current != Some(ChatAgent::chosen(*from)) {
                    self.unknown = true;
                }
                self.current = Some(ChatAgent::Mixed);
                self.several = true;
            }
            TranscriptRecord::Solo { model, .. } => {
                if self.current != Some(ChatAgent::Mixed) {
                    self.unknown = true;
                }
                self.current = Some(ChatAgent::chosen(*model));
                self.several = true;
            }
            _ => {}
        }
    }
    fn author(&self) -> WriterProvenance {
        if self.unknown {
            WriterProvenance::Unknown
        } else if self.several {
            WriterProvenance::SeveralModels
        } else {
            match self.current {
                Some(ChatAgent::Single { model }) => WriterProvenance::Single(model),
                _ => WriterProvenance::Unknown,
            }
        }
    }
}
impl ProvenanceCache {
    fn read(
        &mut self,
        path: &Path,
        identity: &str,
        wanted: &AtomicBool,
    ) -> Option<WriterProvenance> {
        if !wanted.load(Ordering::Acquire) {
            return None;
        }
        let mut tail = match TranscriptTail::open(path) {
            Ok(tail) => tail,
            Err(_) => {
                self.entries.remove(path);
                return Some(WriterProvenance::Unknown);
            }
        };
        let length = match fs::symlink_metadata(path) {
            Ok(info) => info.len(),
            Err(_) => {
                self.entries.remove(path);
                return Some(WriterProvenance::Unknown);
            }
        };
        let mut entry = self
            .entries
            .remove(path)
            .filter(|entry| {
                entry.device == tail.device && entry.inode == tail.inode && length >= entry.length
            })
            .unwrap_or(ProvenanceEntry {
                device: tail.device,
                inode: tail.inode,
                length: 0,
                cursor: 0,
                header: None,
                current: None,
                input: false,
                several: false,
                unknown: false,
            });
        tail.position = entry.cursor;
        tail.committed_position = entry.cursor;
        if entry.header.is_none() {
            tail.bound_initial_header();
        }
        while !entry.unknown {
            if !wanted.load(Ordering::Acquire) {
                return None;
            }
            let stamp = tail.progress_stamp();
            let cursor = tail.committed_position;
            let (records, error) = tail.take_complete_lines_through(length);
            for record in records {
                entry.fold(&record, path);
            }
            if error.is_some() {
                entry.unknown = true;
            }
            entry.cursor = tail.committed_position;
            if tail.prefix_is_settled(length) {
                break;
            }
            if tail.progress_stamp() == stamp && tail.committed_position == cursor {
                // Unfinished prefix may hide a provider change in the unread tail; mark unknown.
                entry.unknown = true;
                break;
            }
        }
        entry.length = length;
        if !fs::symlink_metadata(path).is_ok_and(|info| {
            info.is_file()
                && info.dev() == tail.device
                && info.ino() == tail.inode
                && info.len() >= length
        }) {
            entry.unknown = true;
        }
        if entry
            .header
            .as_ref()
            .is_none_or(|header| header.uuid != identity)
        {
            entry.unknown = true;
        }
        let author = entry.author();
        self.entries.insert(path.to_owned(), entry);
        Some(author)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TreeChat {
    pub(crate) identity: String,
    /// Its number in the chat list, or `None` where its transcript cannot be
    /// read.
    pub(crate) number: Option<u64>,
    pub(crate) author: WriterProvenance,
    pub(crate) parent: Option<usize>,
    pub(crate) depth: usize,
    branch: Option<String>,
    base_branch: Option<String>,
    base_oid: Option<String>,
    /// The commit it last reported and the one its coordinator found
    /// integrated, which its own work is followed down from as well as from
    /// its branch.
    reported: Vec<String>,
}

impl TreeChat {
    pub(crate) fn name(&self) -> String {
        match (self.number, self.author) {
            (Some(number), WriterProvenance::Single(model)) => {
                format!("chat {number} ({})", model.label())
            }
            (Some(number), WriterProvenance::SeveralModels) => {
                format!("chat {number} (several models)")
            }
            (Some(number), WriterProvenance::Unknown) => format!("chat {number} (model unknown)"),
            (None, _) => "a chat whose transcript cannot be read".to_owned(),
        }
    }

    /// Whether every edit this chat makes to the gate and the VM harness is
    /// trusted: it is answered by one Flagship model alone.
    pub(crate) fn trusted_with_the_harness(&self) -> bool {
        matches!(
            self.author,
            WriterProvenance::Single(model) if model.repair_model().is_flagship()
        )
    }
}

/// Topological order: chats[0] is root and every parent precedes its children.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CoordinatorTree {
    pub(crate) chats: Vec<TreeChat>,
}

/// Who wrote one path: a chat of the tree, by its place in
/// [`CoordinatorTree::chats`], or work on no chat's own line, which reached
/// the tree by a merge from outside it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Writer {
    Chat(usize),
    Outside,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FileAuthors {
    pub(crate) writers: Vec<Writer>,
    /// The file is part of the gate or the VM harness, and a writer is not
    /// trusted to change it.
    pub(crate) flagged: bool,
    /// What the line under the file says before the chains of chats: that
    /// they wrote it, and on a flagged file that they are not trusted to.
    pub(crate) lead: String,
    /// The chains of chats from the card's own chat down to each writer the
    /// lead speaks of. A line too long for the card keeps its end, which
    /// names the writer and its model.
    pub(crate) chains: String,
    pub(crate) line: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ChangedFilesAuthors {
    /// The list is shown and who wrote each file is still being read; the
    /// second answer to the request `request` brings it.
    Reading {
        request: u64,
    },
    /// One for each file the card lists, in its order.
    Read(Vec<FileAuthors>),
    Unavailable(String),
}

impl ChangedFilesAuthors {
    pub(crate) fn files(&self) -> Option<&[FileAuthors]> {
        match self {
            Self::Read(files) => Some(files),
            Self::Reading { .. } | Self::Unavailable(_) => None,
        }
    }

    pub(crate) fn flagged(&self) -> usize {
        self.files()
            .unwrap_or_default()
            .iter()
            .filter(|file| file.flagged)
            .count()
    }
}

impl FileAuthors {
    pub(crate) fn unavailable() -> Self {
        let mut result = Self::reading();
        result.lead = "Who wrote each file could not be read".to_owned();
        result.line = result.lead.clone();
        result
    }

    pub(crate) fn reading() -> Self {
        let lead = "Reading who wrote this file…".to_owned();
        Self {
            writers: Vec::new(),
            flagged: false,
            line: lead.clone(),
            lead,
            chains: String::new(),
        }
    }
}

pub(crate) struct CoordinatorFamily {
    root: String,
    children: BTreeMap<String, Vec<String>>,
}

/// Finds `chat`'s coordinator family (`None` if not a coordinator with children). Kept separate
/// from `CoordinatorFamily::tree` so the file list waits only for one store listing, deferring
/// per-chat transcript opens until after the list renders.
pub(crate) fn find_coordinator_family(
    store: &ChatStore,
    chat: &str,
) -> Result<Option<CoordinatorFamily>> {
    crate::validate_chat_identity(chat)?;
    let children = store.coordinator_families()?;
    if !children.contains_key(chat)
        && crate::coordination::coordinator_authority(store, chat).is_none()
    {
        return Ok(None);
    }
    Ok(Some(CoordinatorFamily {
        root: chat.to_owned(),
        children,
    }))
}

impl CoordinatorFamily {
    /// The tree of the card's chat: it and every chat it, or a chat below
    /// it, started, each as the store says, the card's own chat first.
    pub(crate) fn tree(&self, store: &ChatStore) -> Result<CoordinatorTree> {
        let mut chats = vec![tree_chat(store, &self.root, None, 0)];
        let mut known = BTreeSet::from([self.root.clone()]);
        let mut next = 0;
        while next < chats.len() {
            let parent = next;
            next += 1;
            let mut children = self
                .children
                .get(&chats[parent].identity)
                .cloned()
                .unwrap_or_default();
            // The store lists them in no particular order; the card's is fixed.
            children.sort();
            for child in children {
                if !known.insert(child.clone()) {
                    continue;
                }
                let depth = chats[parent].depth + 1;
                chats.push(tree_chat(store, &child, Some(parent), depth));
            }
        }
        Ok(CoordinatorTree { chats })
    }
}

/// What the chat store says about one chat of the tree. A record that
/// cannot be read leaves what it would have said unknown rather than failing
/// the card: an unknown model is trusted with nothing.
fn tree_chat(store: &ChatStore, identity: &str, parent: Option<usize>, depth: usize) -> TreeChat {
    let header = crate::open_chat_log_header(&store.log_path(identity))
        .ok()
        .flatten();
    let mut reported = Vec::new();
    if parent.is_some() {
        if let Ok(Some(report)) = store.read_child_report(identity) {
            reported.extend(report.commit);
        }
        if let Ok(Some(setting)) = store.read_child_setting(identity) {
            reported.extend(setting.integrated);
        }
    }
    TreeChat {
        identity: identity.to_owned(),
        number: header.as_ref().map(|header| header.chat),
        author: WriterProvenance::Unknown,
        parent,
        depth,
        branch: header.as_ref().map(|header| header.branch.clone()),
        base_branch: header.as_ref().map(|header| header.base_branch.clone()),
        base_oid: header.as_ref().map(|header| header.base_oid.clone()),
        reported,
    }
}

/// Checks whether `path` is in the gate (`scripts/`) or VM harness (`tests/vm/`), which an
/// untrusted model's repair may not change without a person's decision.
fn harness_part(path: &str) -> Option<&'static str> {
    if path.starts_with("scripts/") {
        Some("the gate")
    } else if path == "tests/vm" || path.starts_with("tests/vm/") {
        Some("the VM harness")
    } else {
        None
    }
}

struct Owners {
    /// Each commit's owners: the deepest chats whose own line holds it.
    by_commit: BTreeMap<String, Vec<usize>>,
    depth: BTreeMap<String, usize>,
}

impl Owners {
    fn note(&mut self, oid: &str, chat: usize, depth: usize) {
        match self.depth.get(oid).copied() {
            Some(known) if known > depth => {}
            Some(known) if known == depth => {
                let owners = self.by_commit.entry(oid.to_owned()).or_default();
                if !owners.contains(&chat) {
                    owners.push(chat);
                }
            }
            _ => {
                self.depth.insert(oid.to_owned(), depth);
                self.by_commit.insert(oid.to_owned(), vec![chat]);
            }
        }
    }

    fn of(&self, oid: &str) -> Vec<Writer> {
        match self.by_commit.get(oid) {
            Some(chats) => chats.iter().copied().map(Writer::Chat).collect(),
            None => vec![Writer::Outside],
        }
    }
}

/// What each of `names` names as a commit — branch references and recorded
/// commits alike — asked of Git in stdin-chunked batches rather than one or
/// two each. A name the repository holds no commit for is absent from the
/// answer.
fn resolve_commits(git: &CardGit, names: &[String]) -> Result<BTreeMap<String, String>> {
    let mut resolved = BTreeMap::new();
    if names.is_empty() {
        return Ok(resolved);
    }
    let description = "look up the commits of a coordinator's chats";
    for (range, input) in crate::stdin_line_batches(names)? {
        git.check_interest()?;
        // A lookup of names among the repository's objects opens no worktree
        // file: it runs as every read of the repository without a work tree does.
        let mut command = git
            .chat()
            .repository()
            .cat_file(&["--batch-check=%(objecttype) %(objectname)"])?
            .into_command();
        let output = crate::streaming_command_bytes_with_input(
            &mut command,
            description,
            input.as_bytes(),
            Duration::from_secs(120),
        )?;
        if !output.status.success() {
            return Err(command_failure(description, &output));
        }
        let text = String::from_utf8(output.stdout).context("Git named a commit in non-UTF-8")?;
        // One line for each name asked, in order: the object's type and name, or
        // the name asked and why Git has no object for it.
        for (name, line) in names[range].iter().zip(text.lines()) {
            if let Some(oid) = line.strip_prefix("commit ") {
                if is_full_oid(oid) {
                    resolved.insert(name.clone(), oid.to_owned());
                }
            }
        }
    }
    Ok(resolved)
}

/// Computes per-commit chat ownership in `git` (`own` belongs to the card's own chat). Batches all
/// child tips/starts lookups and reads child reflogs straight from the common Git directory.
fn read_owners(
    store: &ChatStore,
    git: &CardGit,
    repository: &str,
    tree: &CoordinatorTree,
    own: &[OwnCommit],
) -> Result<Owners> {
    let mut owners = Owners {
        by_commit: BTreeMap::new(),
        depth: BTreeMap::new(),
    };
    for commit in own {
        owners.note(&commit.oid, 0, 0);
    }
    struct ChildLine {
        index: usize,
        reference: String,
        facts: BranchHistoryFacts,
        start: Option<String>,
        base_branch: String,
    }
    git.check_interest()?;
    let common = git.chat().repository().path().to_path_buf();
    let mut lines = Vec::new();
    let mut names = Vec::new();
    for (index, chat) in tree.chats.iter().enumerate().skip(1) {
        let Some(branch) = &chat.branch else {
            continue;
        };
        let reference = format!("refs/heads/{branch}");
        // A branch whose reflog cannot be read is read as its line stands.
        let facts = reflog_facts_at(&common.join("logs").join(&reference)).unwrap_or_default();
        let recorded = store
            .read_chat_worktrees(&chat.identity)
            .ok()
            .and_then(|worktrees| worktrees.repository(repository).cloned());
        let (start, base_branch) = match recorded {
            Some(record) => (Some(record.start_oid), record.base_branch),
            None if repository == crate::workspace::SEEDDESK_REPOSITORY_NAME => (
                chat.base_oid.clone(),
                chat.base_branch.clone().unwrap_or_default(),
            ),
            None => (None, String::new()),
        };
        names.push(reference.clone());
        // A report names a SeedDesk commit; in an asset repository it names
        // nothing, and is passed over like any commit the repository lacks.
        names.extend(chat.reported.iter().cloned());
        names.extend(facts.created_from.iter().cloned());
        names.extend(start.iter().cloned());
        lines.push(ChildLine {
            index,
            reference,
            facts,
            start,
            base_branch,
        });
    }
    let resolved = resolve_commits(git, &names)?;
    for line in lines {
        let chat = &tree.chats[line.index];
        let mut tips = Vec::new();
        for name in std::iter::once(&line.reference).chain(&chat.reported) {
            if let Some(tip) = resolved.get(name) {
                if !tips.contains(tip) {
                    tips.push(tip.clone());
                }
            }
        }
        // Without the commit it started on, nothing tells its own work from
        // the history beneath it.
        let Some(floor) = [&line.facts.created_from, &line.start]
            .into_iter()
            .flatten()
            .find_map(|candidate| resolved.get(candidate))
        else {
            continue;
        };
        let canonical = format!("refs/heads/{}", line.base_branch);
        let mut own_commits = BTreeSet::new();
        for tip in &tips {
            if own_commits.contains(tip) {
                continue;
            }
            let walked = own_line(git, tip, Some(floor), &line.facts, &canonical)
                .with_context(|| format!("read the own commits of {}", chat.name()))?;
            own_commits.extend(walked.commits.into_iter().map(|commit| commit.oid));
        }
        for oid in own_commits {
            owners.note(&oid, line.index, chat.depth);
        }
    }
    Ok(owners)
}

/// What one merge the card's chat made brought in from its other sides:
/// every commit there that is no merge, with the paths it touched, and every
/// merge there, whose own resolution is read apart.
#[derive(Default)]
struct ImportedWork {
    touched: BTreeMap<String, Vec<String>>,
    merges: Vec<String>,
}

/// Read what `merge` imported, each side in one `git log` that lists every
/// commit with its parents and the paths it touched; a merge there lists
/// none, and is known by its parents.
fn imported_work(git: &CardGit, merge: &OwnCommit) -> Result<ImportedWork> {
    let mut work = ImportedWork::default();
    let mut seen_merges = BTreeSet::new();
    let Some((ours, sides)) = merge.imported_from() else {
        return Ok(work);
    };
    for side in sides {
        let range = format!("{ours}..{side}");
        git.check_interest()?;
        let output = git.chat().streaming_stdout(
            git.chat().repository().log(&[
                "--no-renames",
                "-z",
                "--name-status",
                "--format=%H %P",
                &range,
                "--",
            ]),
            "list the commits a merge brought in",
        )?;
        let mut current: Option<String> = None;
        let mut tokens = output.split('\0');
        while let Some(token) = tokens.next() {
            let token = token.strip_prefix('\n').unwrap_or(token);
            if token.is_empty() {
                continue;
            }
            let words = token.split(' ').collect::<Vec<_>>();
            if words.iter().all(|word| is_full_oid(word)) {
                current = (words.len() <= 2).then(|| words[0].to_owned());
                if words.len() > 2 && seen_merges.insert(words[0].to_owned()) {
                    work.merges.push(words[0].to_owned());
                }
                continue;
            }
            let Some(path) = tokens.next() else {
                break;
            };
            if let Some(oid) = &current {
                work.touched
                    .entry(path.to_owned())
                    .or_default()
                    .push(oid.clone());
            }
        }
    }
    Ok(work)
}

/// Attributes each listed file of `work` using `git` queries already cached for that checkout;
/// `repository` is `None` for SeedDesk and the asset repository name otherwise.
pub(crate) fn attribute_chat_work(
    store: &ChatStore,
    git: &CardGit,
    repository: Option<&str>,
    work: &ChatWork,
    tree: &CoordinatorTree,
) -> Result<Vec<FileAuthors>> {
    git.check_interest()?;
    let name = repository.unwrap_or(crate::workspace::SEEDDESK_REPOSITORY_NAME);
    let owners = read_owners(store, git, name, tree, &work.commits)?;
    let commits = work
        .commits
        .iter()
        .map(|commit| (commit.oid.as_str(), commit))
        .collect::<BTreeMap<_, _>>();
    let listed_merges = work
        .files
        .iter()
        .filter_map(|file| work.touches.get(&file.path))
        .flat_map(|touches| touches.commits.iter())
        .filter(|oid| commits.get(oid.as_str()).is_some_and(|commit| commit.merge))
        .cloned()
        .collect::<BTreeSet<_>>();
    let mut imported = BTreeMap::new();
    let mut seen_resolved = listed_merges.clone();
    let mut resolved = listed_merges.iter().cloned().collect::<Vec<_>>();
    for merge in &listed_merges {
        let brought = imported_work(git, commits[merge.as_str()])?;
        for inner in &brought.merges {
            if seen_resolved.insert(inner.clone()) {
                resolved.push(inner.clone());
            }
        }
        imported.insert(merge.clone(), brought);
    }
    let resolutions =
        merge_resolution_paths_checked(git.chat(), &resolved, &|| git.check_interest())?;

    let mut files = Vec::with_capacity(work.files.len());
    for file in &work.files {
        let mut writers = BTreeSet::new();
        if let Some(touches) = work.touches.get(&file.path) {
            if touches.uncommitted {
                writers.insert(Writer::Chat(0));
            }
            for oid in &touches.commits {
                let merge = commits.get(oid.as_str()).is_some_and(|commit| commit.merge);
                if !merge {
                    writers.extend(owners.of(oid));
                    continue;
                }
                if resolutions
                    .get(oid)
                    .is_some_and(|paths| paths.contains(&file.path))
                {
                    writers.extend(owners.of(oid));
                }
                let Some(brought) = imported.get(oid) else {
                    continue;
                };
                for commit in brought.touched.get(&file.path).into_iter().flatten() {
                    writers.extend(owners.of(commit));
                }
                for inner in &brought.merges {
                    if resolutions
                        .get(inner)
                        .is_some_and(|paths| paths.contains(&file.path))
                    {
                        writers.extend(owners.of(inner));
                    }
                }
            }
        }
        // A path the card lists that no commit read here explains — one only
        // a merge the chat made reached — is the chat's own.
        if writers.is_empty() {
            writers.insert(Writer::Chat(0));
        }
        let writers = writers.into_iter().collect::<Vec<_>>();
        let harness = repository
            .is_none()
            .then(|| harness_part(&file.path))
            .flatten();
        files.push(describe_authors(tree, writers, harness));
    }
    Ok(files)
}

fn chain(tree: &CoordinatorTree, writer: Writer) -> String {
    let Writer::Chat(mut index) = writer else {
        return "a branch outside this coordinator's chats".to_owned();
    };
    let mut names = vec![tree.chats[index].name()];
    while let Some(parent) = tree.chats[index].parent {
        names.push(tree.chats[parent].name());
        index = parent;
    }
    names.reverse();
    names.join(" ← ")
}

fn trusted(tree: &CoordinatorTree, writer: Writer) -> bool {
    match writer {
        Writer::Chat(index) => tree.chats[index].trusted_with_the_harness(),
        Writer::Outside => false,
    }
}

fn describe_authors(
    tree: &CoordinatorTree,
    writers: Vec<Writer>,
    harness: Option<&str>,
) -> FileAuthors {
    let (untrusted, trusted): (Vec<Writer>, Vec<Writer>) = writers
        .iter()
        .copied()
        .partition(|writer| !trusted(tree, *writer));
    let chains = |writers: &[Writer]| {
        writers
            .iter()
            .map(|writer| chain(tree, *writer))
            .collect::<Vec<_>>()
            .join("; ")
    };
    let (flagged, lead, chains) = match harness {
        Some(part) if !untrusted.is_empty() => {
            let lead = if trusted.is_empty() {
                format!("Written by a model not trusted to change {part}:")
            } else {
                format!(
                    "Written by {}, and by a model not trusted to change {part}:",
                    chains(&trusted)
                )
            };
            (true, lead, chains(&untrusted))
        }
        _ => (false, "Written by".to_owned(), chains(&writers)),
    };
    FileAuthors {
        writers,
        flagged,
        line: format!("{lead} {chains}"),
        lead,
        chains,
    }
}

pub(crate) fn describe_attribution(authors: &ChangedFilesAuthors) -> Option<String> {
    match authors {
        ChangedFilesAuthors::Reading { .. } => {
            return Some("Reading who wrote each file".to_owned());
        }
        ChangedFilesAuthors::Unavailable(reason) => {
            return Some(format!("Who wrote each file could not be read: {reason}"));
        }
        ChangedFilesAuthors::Read(_) => {}
    }
    match authors.flagged() {
        0 => None,
        1 => Some(
            "1 file in the gate or VM harness was written by a model not trusted to change it"
                .to_owned(),
        ),
        flagged => Some(format!(
            "{flagged} files in the gate or VM harness were written by a model not trusted to \
             change them"
        )),
    }
}

pub(crate) struct RepositoryWork {
    repository: Option<String>,
    /// The questions the list's read already asked of the repository.
    git: CardGit,
    work: ChatWork,
}

pub(crate) enum AuthorsReading {
    /// The card's chat is no coordinator and started no chat.
    Plain,
    Gathering {
        store: ChatStore,
        family: CoordinatorFamily,
        work: Vec<RepositoryWork>,
    },
    Failed(String),
}

impl AuthorsReading {
    pub(crate) fn start(store: Option<&ChatStore>, chat: &str) -> Self {
        let Some(store) = store else {
            return Self::Plain;
        };
        match find_coordinator_family(store, chat) {
            Ok(None) => Self::Plain,
            Ok(Some(family)) => Self::Gathering {
                store: store.clone(),
                family,
                work: Vec::new(),
            },
            Err(error) => Self::Failed(format!("{error:#}")),
        }
    }

    pub(crate) fn add(&mut self, repository: Option<&str>, git: CardGit, work: ChatWork) {
        if let Self::Gathering { work: kept, .. } = self {
            kept.push(RepositoryWork {
                repository: repository.map(ToOwned::to_owned),
                git,
                work,
            });
        }
    }

    pub(crate) fn shown(&self) -> Option<ChangedFilesAuthors> {
        match self {
            Self::Plain => None,
            Self::Gathering { .. } => Some(ChangedFilesAuthors::Reading { request: 0 }),
            Self::Failed(reason) => Some(ChangedFilesAuthors::Unavailable(reason.clone())),
        }
    }

    pub(crate) fn into_pending(self) -> Option<PendingAuthors> {
        match self {
            Self::Gathering {
                store,
                family,
                work,
            } => Some(PendingAuthors {
                store,
                family,
                work,
            }),
            Self::Plain | Self::Failed(_) => None,
        }
    }
}

pub(crate) struct PendingAuthors {
    store: ChatStore,
    family: CoordinatorFamily,
    work: Vec<RepositoryWork>,
}

impl PendingAuthors {
    #[cfg(test)]
    pub(crate) fn chats(&self) -> usize {
        self.family.tree(&self.store).unwrap().chats.len()
    }

    #[cfg(test)]
    pub(crate) fn read(self) -> ChangedFilesAuthors {
        self.read_if(Arc::new(std::sync::atomic::AtomicBool::new(true)))
            .unwrap()
    }

    #[cfg(test)]
    pub(super) fn read_if(
        self,
        wanted: Arc<std::sync::atomic::AtomicBool>,
    ) -> Option<ChangedFilesAuthors> {
        self.read_if_cached(wanted, &mut ProvenanceCache::default())
    }

    pub(super) fn read_if_cached(
        mut self,
        wanted: Arc<AtomicBool>,
        cache: &mut ProvenanceCache,
    ) -> Option<ChangedFilesAuthors> {
        let mut tree = match self.family.tree(&self.store) {
            Ok(tree) => tree,
            Err(error) if wanted.load(std::sync::atomic::Ordering::Acquire) => {
                return Some(ChangedFilesAuthors::Unavailable(format!("{error:#}")))
            }
            Err(_) => return None,
        };
        let paths = tree
            .chats
            .iter()
            .map(|chat| self.store.log_path(&chat.identity))
            .collect::<BTreeSet<_>>();
        cache.entries.retain(|path, _| paths.contains(path));
        for chat in &mut tree.chats {
            chat.author = cache.read(
                &self.store.log_path(&chat.identity),
                &chat.identity,
                &wanted,
            )?;
        }
        let mut files = Vec::new();
        for kept in &mut self.work {
            if !wanted.load(std::sync::atomic::Ordering::Acquire) {
                return None;
            }
            kept.git.set_interest(wanted.clone());
            match attribute_chat_work(
                &self.store,
                &kept.git,
                kept.repository.as_deref(),
                &kept.work,
                &tree,
            ) {
                Ok(found) => files.extend(found),
                Err(error) if wanted.load(std::sync::atomic::Ordering::Acquire) => {
                    return Some(ChangedFilesAuthors::Unavailable(format!("{error:#}")))
                }
                Err(_) => return None,
            }
        }
        wanted
            .load(std::sync::atomic::Ordering::Acquire)
            .then_some(ChangedFilesAuthors::Read(files))
    }
}

#[cfg(test)]
mod provenance_tests {
    use super::*;
    use crate::frontend::headless::HeadlessMutator;
    use std::os::unix::fs::MetadataExt;

    #[test]
    fn replacing_a_log_inode_never_reuses_its_cached_single_provider() {
        seeddesk_test_seal::seal_test!();
        let mut window = HeadlessMutator::open();
        let identity = "b".repeat(32);
        window.store_started_chat(&identity, &"x".repeat(512));
        let path = window.mutator.chat_store.log_path(&identity);
        let wanted = AtomicBool::new(true);
        let mut cache = ProvenanceCache::default();
        let initial = cache.read(&path, &identity, &wanted).unwrap();
        let WriterProvenance::Single(model) = initial else {
            panic!("fixture is single")
        };
        let original = fs::read(&path).unwrap();
        let created_line = original
            .split_inclusive(|byte| *byte == b'\n')
            .next()
            .unwrap();
        let mut mixed_line = serde_json::to_vec(&TranscriptRecord::Mixed { from: model }).unwrap();
        mixed_line.push(b'\n');
        assert!(created_line.len() + mixed_line.len() < original.len());
        let mut replacement = created_line.to_vec();
        replacement.extend(mixed_line);
        // The cached cursor is beyond Mixed, inside the replacement's padding
        // record. Only inode invalidation restarts at Created and sees Mixed.
        let padding = TranscriptRecord::System {
            text: "complete padding".repeat(original.len()),
            at_unix_ms: None,
        };
        replacement.extend(serde_json::to_vec(&padding).unwrap());
        replacement.push(b'\n');
        let staged = path.with_extension("replacement");
        seeddesk_atomic_file::write(&staged, &replacement).unwrap();
        let before = fs::metadata(&path).unwrap();
        fs::rename(&staged, &path).unwrap();
        let after = fs::metadata(&path).unwrap();
        assert_ne!((before.dev(), before.ino()), (after.dev(), after.ino()));
        assert!(after.len() >= before.len());
        assert_eq!(
            cache.read(&path, &identity, &wanted),
            Some(WriterProvenance::SeveralModels)
        );
    }

    #[test]
    fn provenance_cache_tails_a_captured_prefix_and_never_reuses_corrupt_trust() {
        seeddesk_test_seal::seal_test!();
        let mut window = HeadlessMutator::open();
        let identity = "a".repeat(32);
        window.store_chat(&identity);
        let store = &window.mutator.chat_store;
        let path = store.log_path(&identity);
        let wanted = AtomicBool::new(true);
        let mut cache = ProvenanceCache::default();
        let initial = cache.read(&path, &identity, &wanted).unwrap();
        let first_cursor = cache.entries[&path].cursor;
        let model = match initial {
            WriterProvenance::Single(model) => model,
            _ => panic!("fixture is single"),
        };
        assert_eq!(cache.read(&path, &identity, &wanted), Some(initial));
        assert_eq!(cache.entries[&path].cursor, first_cursor);
        let mut recorder = store.open_recorder(&identity).unwrap();
        // A single read may collect more than the per-poll record allowance;
        // provider changes beyond that allowance must still be folded.
        for _ in 0..300 {
            recorder
                .record(&TranscriptRecord::System {
                    text: "unchanged provider".into(),
                    at_unix_ms: None,
                })
                .unwrap();
        }
        recorder
            .record(&TranscriptRecord::System {
                text: "x".repeat(1024 * 1024),
                at_unix_ms: None,
            })
            .unwrap();
        recorder
            .record(&TranscriptRecord::Mixed { from: model })
            .unwrap();
        recorder
            .record(&TranscriptRecord::Solo { model, fed: 0 })
            .unwrap();
        drop(recorder);
        assert_eq!(
            cache.read(&path, &identity, &wanted),
            Some(WriterProvenance::SeveralModels)
        );
        assert!(cache.entries[&path].cursor > first_cursor);
        // A partial append is not a provider change; completion makes it one.
        use std::io::Write;
        let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(b"{\"type\":\"future_provider_state\"")
            .unwrap();
        assert_eq!(
            cache.read(&path, &identity, &wanted),
            Some(WriterProvenance::SeveralModels)
        );
        file.write_all(b"}\n").unwrap();
        assert_eq!(
            cache.read(&path, &identity, &wanted),
            Some(WriterProvenance::Unknown)
        );
        // A shorter replacement with an incomplete Created record stays Unknown.
        let saved = path.with_extension("old");
        fs::rename(&path, &saved).unwrap();
        #[allow(clippy::disallowed_methods)]
        // atomic-write: exempt a transcript replacement fixture
        fs::write(
            &path,
            fs::read(&saved)
                .unwrap()
                .split(|byte| *byte == b'\n')
                .next()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            cache.read(&path, &identity, &wanted),
            Some(WriterProvenance::Unknown)
        );
        wanted.store(false, Ordering::Release);
        assert_eq!(cache.read(&path, &identity, &wanted), None);
    }
}
