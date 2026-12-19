//! Repository-wide, experience-backed suggestions. Stored beside chat history,
//! outside every proposal, and reached by agents through their existing portal.

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::OpenOptions,
    io::{self, BufReader},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

use crate::{ChatAgent, ChatStore, ChatWorkspace};

mod locking;
#[cfg(test)]
mod tests;
pub mod tools;

pub const MAX_ENTRIES: usize = 1024;
pub const MAX_JUDGEMENTS: usize = 256;
pub const MAX_TITLE_BYTES: usize = 240;
pub const MAX_DESCRIPTION_BYTES: usize = 4096;
pub const MAX_REASON_BYTES: usize = 1024;
pub const MAX_PLAN_BYTES: usize = 2048;
const DIRECTORY: &str = "mutator-harness-wishlist-v1";
const IMPLEMENTATION_INSTRUCTION: &str = "Implement this SeedDesk harness improvement end to end. Verify the reported gap against the current harness first, use the supporting chats and repairs as evidence, and make the resulting capability discoverable to future chats.";
/// Clipboard copies use this exact prefix; pasting into a message field renders a rich badge while
/// pasting elsewhere leaves a plain reference.
pub const REFERENCE_PREFIX: &str = "seeddesk-wishlist:";
/// Program-output budget for the transported preview of an entry. The full
/// person-authored comments remain in the store and panel.
pub const MAX_REFERENCE_CONTEXT_BYTES: usize = 24 * 1024;

/// Legacy Merge Manager repairs filed answers under each repair's identity and remain readable as
/// repairs. Chat is the unserialized default so chat-only stores read identically to pre-repair
/// stores.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    MergeManagerRepair,
    #[default]
    #[serde(other)]
    Chat,
}

impl Source {
    fn is_chat(&self) -> bool {
        *self == Self::Chat
    }

    pub fn noun(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::MergeManagerRepair => "repair",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Contributor<'a> {
    pub identity: &'a str,
    pub source: Source,
}

impl<'a> Contributor<'a> {
    pub const fn chat(identity: &'a str) -> Self {
        Self {
            identity,
            source: Source::Chat,
        }
    }
}

/// The operation a Merge Manager repair is named by in the manager's history
/// and in its log file names, for a repair counted under `identity`.
pub fn repair_operation(identity: &str) -> String {
    uuid::Uuid::try_parse(identity).map_or_else(
        |_| identity.to_owned(),
        |operation| operation.hyphenated().to_string(),
    )
}

/// How a text handed to a chat names one contributor: a chat as the link that
/// opens it, a repair by the operation the manager's history names it by,
/// because there is no chat to open.
pub fn contributor_reference(
    source: Source,
    identity: &str,
    role: &str,
    number: Option<usize>,
) -> String {
    let number = number.map_or_else(String::new, |number| format!(" {number}"));
    match source {
        Source::Chat => format!("[{role} chat{number}](chat:{identity})"),
        Source::MergeManagerRepair => format!(
            "{role} Merge Manager repair{number} (operation {})",
            repair_operation(identity)
        ),
    }
}

/// How many chats and Merge Manager repairs gave one answer, in words. Only
/// chats and repairs are counted separately; a list with only ordinary chats
/// retains its existing wording.
pub fn tally(judgements: &[Judgement]) -> String {
    let mut counts = Vec::new();
    for (source, singular, plural) in [
        (Source::Chat, "chat", "chats"),
        (
            Source::MergeManagerRepair,
            "Merge Manager repair",
            "Merge Manager repairs",
        ),
    ] {
        let count = judgements.iter().filter(|j| j.source == source).count();
        if count > 0 {
            counts.push(format!(
                "{count} {}",
                if count == 1 { singular } else { plural }
            ));
        }
    }
    if counts.is_empty() {
        "0 chats".into()
    } else {
        counts.join(" and ")
    }
}

/// Records one contributor's endorsement or objection with its reason. Endorsements and objections
/// are counted separately and never cancel into a net score.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Judgement {
    /// The contributor's identity: a chat's, or a repair's own.
    pub chat: String,
    pub reason: String,
    pub created_unix_ms: u64,
    #[serde(default, skip_serializing_if = "Source::is_chat")]
    pub source: Source,
}

/// Human-only comments on an entry; no agent tool writes them, and judging agents read and answer
/// them in their reason.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Comment {
    pub text: String,
    pub created_unix_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The chat needed this improvement during its own task.
    Endorse,
    /// The entry is factually wrong or already implemented.
    Object,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub id: String,
    pub title: String,
    pub problem: String,
    pub improvement: String,
    pub benefit: String,
    pub creator: String,
    #[serde(default, skip_serializing_if = "Source::is_chat")]
    pub creator_source: Source,
    pub created_unix_ms: u64,
    pub endorsements: Vec<Judgement>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub objections: Vec<Judgement>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub comments: Vec<Comment>,
    pub preparation: Option<Preparation>,
}

/// Written before chat publication and retained until removal is durable; replays use the
/// idempotent chat transaction. Existing chats adopting an entry reuse this shape with created=true
/// to share the same lifecycle.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Preparation {
    pub identity: String,
    pub chat_number: u64,
    pub agent: ChatAgent,
    base_oid: String,
    base_branch: String,
    /// Whether the chat is durably published; distinguishes an interrupted creation (offering
    /// Retry) from an active chat whose entry waits until merge.
    #[serde(default)]
    pub created: bool,
    /// Present when the chat existed before it took the entry on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adoption: Option<Adoption>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Adoption {
    pub plan: String,
    /// When the chat asked. Only work it proposed from then on is the entry's
    /// work: a chat that merged something earlier has not answered the entry
    /// by having done so.
    pub requested_unix_ms: u64,
    pub accepted_unix_ms: u64,
}

pub struct AdoptingChat<'a> {
    pub identity: &'a str,
    pub chat_number: u64,
    pub agent: ChatAgent,
    pub base_oid: &'a str,
    pub base_branch: &'a str,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MergedWork {
    pub chats: BTreeSet<String>,
    /// For each chat with a proposal in the merge area, when the latest of
    /// those proposals was submitted.
    pub latest_proposal_unix_ms: BTreeMap<String, u64>,
}

impl MergedWork {
    pub fn chats<'a>(chats: impl IntoIterator<Item = &'a str>) -> Self {
        Self {
            chats: chats.into_iter().map(str::to_owned).collect(),
            latest_proposal_unix_ms: BTreeMap::new(),
        }
    }

    pub fn proposal(&mut self, chat: &str, submitted_unix_ms: u64) {
        self.chats.insert(chat.to_owned());
        let latest = self
            .latest_proposal_unix_ms
            .entry(chat.to_owned())
            .or_default();
        *latest = (*latest).max(submitted_unix_ms);
    }

    pub fn extend(&mut self, newer: Self) {
        self.chats.extend(newer.chats);
        for (chat, submitted_unix_ms) in newer.latest_proposal_unix_ms {
            self.proposal(&chat, submitted_unix_ms);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.chats.is_empty()
    }

    pub fn clear(&mut self) {
        self.chats.clear();
        self.latest_proposal_unix_ms.clear();
    }

    /// Whether the merge area holds the work `preparation`'s entry asked
    /// for: any of a chat the wishlist started for it, and only work an
    /// existing chat proposed once it asked to take the entry on.
    fn answers(&self, preparation: &Preparation) -> bool {
        if !preparation.created {
            return false;
        }
        match &preparation.adoption {
            None => self.chats.contains(&preparation.identity),
            Some(adoption) => self
                .latest_proposal_unix_ms
                .get(&preparation.identity)
                .is_some_and(|latest| *latest >= adoption.requested_unix_ms),
        }
    }
}

impl Entry {
    pub fn draft_owner_snapshot(&self) -> Self {
        Self {
            id: self.id.clone(),
            title: self.title.clone(),
            problem: self.problem.clone(),
            improvement: self.improvement.clone(),
            benefit: self.benefit.clone(),
            creator: self.creator.clone(),
            creator_source: self.creator_source,
            created_unix_ms: self.created_unix_ms,
            endorsements: self.endorsements.clone(),
            objections: self.objections.clone(),
            comments: Vec::new(),
            preparation: self.preparation.clone(),
        }
    }

    fn try_clone_comments(&self) -> Result<Self> {
        let mut comments = Vec::new();
        comments.try_reserve_exact(self.comments.len())?;
        for comment in &self.comments {
            comments.push(Comment {
                text: copy_comment(&comment.text)?,
                created_unix_ms: comment.created_unix_ms,
            });
        }
        Ok(Self {
            id: self.id.clone(),
            title: self.title.clone(),
            problem: self.problem.clone(),
            improvement: self.improvement.clone(),
            benefit: self.benefit.clone(),
            creator: self.creator.clone(),
            creator_source: self.creator_source,
            created_unix_ms: self.created_unix_ms,
            endorsements: self.endorsements.clone(),
            objections: self.objections.clone(),
            comments,
            preparation: self.preparation.clone(),
        })
    }

    pub fn retained_bytes(&self) -> usize {
        let strings = [
            &self.id,
            &self.title,
            &self.problem,
            &self.improvement,
            &self.benefit,
            &self.creator,
        ];
        let judgements = |judgements: &Vec<Judgement>| {
            judgements.capacity() * std::mem::size_of::<Judgement>()
                + judgements
                    .iter()
                    .map(|judgement| judgement.chat.capacity() + judgement.reason.capacity())
                    .sum::<usize>()
        };
        strings.iter().map(|text| text.capacity()).sum::<usize>()
            + judgements(&self.endorsements)
            + judgements(&self.objections)
            + self.comments.capacity() * std::mem::size_of::<Comment>()
            + self
                .comments
                .iter()
                .map(|comment| comment.text.capacity())
                .sum::<usize>()
            + self.preparation.as_ref().map_or(0, |preparation| {
                preparation.identity.capacity()
                    + preparation.base_oid.capacity()
                    + preparation.base_branch.capacity()
                    + preparation
                        .adoption
                        .as_ref()
                        .map_or(0, |adoption| adoption.plan.capacity())
            })
    }

    pub fn adopted_plan(&self) -> Option<&str> {
        self.preparation
            .as_ref()
            .and_then(|preparation| preparation.adoption.as_ref())
            .map(|adoption| adoption.plan.as_str())
    }

    pub fn implementing_chat(&self) -> Option<&str> {
        self.preparation
            .as_ref()
            .filter(|preparation| preparation.created)
            .map(|preparation| preparation.identity.as_str())
    }

    /// Most recent support timestamp, seeded with created_unix_ms so unendorsed entries sort by
    /// creation and backward clock skew on an endorsement never moves an entry earlier.
    pub fn latest_support_unix_ms(&self) -> u64 {
        self.endorsements
            .iter()
            .fold(self.created_unix_ms, |latest, endorsement| {
                latest.max(endorsement.created_unix_ms)
            })
    }

    pub fn judged_by(&self, chat: &str) -> bool {
        self.creator == chat
            || self
                .endorsements
                .iter()
                .chain(&self.objections)
                .any(|judgement| judgement.chat == chat)
    }

    /// Whether a created chat is carrying this entry; underway entries stay listed until merged so
    /// the user can read or delete them, but accept no further judgements.
    pub fn chat_is_underway(&self) -> bool {
        self.preparation
            .as_ref()
            .is_some_and(|preparation| preparation.created)
    }

    pub fn reference(&self) -> String {
        format!("{REFERENCE_PREFIX}{}", self.id)
    }

    /// Snapshot text handed to a chat referencing this entry. Rich clipboard copies freeze it at
    /// Copy (surviving edits or deletion), plain-text references resolve at Paste, and attached
    /// snapshots survive later store changes.
    pub fn reference_context(&self) -> String {
        let mut text = format!(
            "Harness wishlist entry: {}\nEntry: {}\nCreated: {}\nNeeded by: {}\nFound wrong or already built by: {}\n\nProblem encountered:\n{}\n\nProposed improvement:\n{}\n\nHow it would have helped:\n{}\n",
            self.title,
            self.id,
            crate::manager_event_timestamp(self.created_unix_ms),
            tally(&self.endorsements),
            tally(&self.objections),
            self.problem,
            self.improvement,
            self.benefit,
        );
        let omitted = self.push_contributors(&mut text, Some(MAX_REFERENCE_CONTEXT_BYTES));
        // An entry longer than one reference may carry is cut at a character
        // boundary and says so, rather than being handed over as text that
        // stops mid-sentence for no stated reason.
        if omitted || text.len() > MAX_REFERENCE_CONTEXT_BYTES {
            let note = "\n[The rest of this entry was too long to carry into the message. Open Harness wishlist to read it whole.]\n";
            let room = MAX_REFERENCE_CONTEXT_BYTES.saturating_sub(note.len());
            let mut cut = room.min(text.len());
            while cut > 0 && !text.is_char_boundary(cut) {
                cut -= 1;
            }
            text.truncate(cut);
            text.push_str(note);
        }
        text
    }

    /// Opening message for a chat created from this entry, linking back to it. Uses a fixed link
    /// label because entry titles may contain brackets that would break Markdown links.
    pub fn opening(&self) -> String {
        let mut opening = format!(
            "{IMPLEMENTATION_INSTRUCTION}\n\n{}\n[Open this entry in Harness wishlist]({})\n\nCreated: {}\nAlso needed by: {}\nFound wrong or already built by: {}\n\nProblem encountered:\n{}\n\nProposed improvement:\n{}\n\nHow it would have helped:\n{}\n",
            self.title,
            self.reference(),
            crate::manager_event_timestamp(self.created_unix_ms),
            tally(&self.endorsements),
            tally(&self.objections),
            self.problem,
            self.improvement,
            self.benefit,
        );
        self.push_contributors(&mut opening, None);
        opening
    }

    /// Message sent when an existing chat adopts an entry: places the agreed plan above the entry
    /// (plan wins on conflict) and bounds the entry via reference_context so supporters never bloat
    /// the message.
    pub fn adoption_message(&self, plan: &str) -> String {
        format!(
            "The person accepted: this chat now implements the harness wishlist entry \"{}\" ({}). The entry is marked as this chat's work, takes no further +1 or -1, and leaves the wishlist once work this chat proposed after asking reaches the merge area.\n\nWhat you said you would build, which the person accepted:\n{plan}\n\n{IMPLEMENTATION_INSTRUCTION} Where the entry below differs from what you and the person agreed in this conversation, the agreement wins.\n\n{}",
            self.title,
            self.reference(),
            self.reference_context(),
        )
    }

    /// Every contributor's say on this entry and the person's comments, in the
    /// order a reference and an opening both carry them. A repair's log is
    /// kept by the merge manager under the operation it is named by here.
    fn push_contributors(&self, text: &mut String, budget: Option<usize>) -> bool {
        let mut omitted = false;
        text.push('\n');
        text.push_str(&contributor_reference(
            self.creator_source,
            &self.creator,
            "Original supporting",
            None,
        ));
        text.push('\n');
        for (index, endorsement) in self.endorsements.iter().enumerate() {
            text.push_str(&format!(
                "\n{} — {}\n{}\n",
                contributor_reference(
                    endorsement.source,
                    &endorsement.chat,
                    "Supporting",
                    Some(index + 1)
                ),
                crate::manager_event_timestamp(endorsement.created_unix_ms),
                endorsement.reason,
            ));
        }
        for (index, objection) in self.objections.iter().enumerate() {
            text.push_str(&format!(
                "\n{} — {}\nThis {} found the entry wrong or already built: {}\n",
                contributor_reference(
                    objection.source,
                    &objection.chat,
                    "Objecting",
                    Some(index + 1)
                ),
                crate::manager_event_timestamp(objection.created_unix_ms),
                objection.source.noun(),
                objection.reason,
            ));
        }
        for comment in &self.comments {
            if budget.is_some_and(|limit| text.len() > limit) {
                omitted = true;
                break;
            }
            text.push_str(&format!(
                "\nWritten by the person reading the wishlist — {}\n",
                crate::manager_event_timestamp(comment.created_unix_ms)
            ));
            let mut end = budget.map_or(comment.text.len(), |limit| {
                limit
                    .saturating_add(1)
                    .saturating_sub(text.len())
                    .min(comment.text.len())
            });
            while end > 0 && !comment.text.is_char_boundary(end) {
                end -= 1;
            }
            omitted |= end < comment.text.len();
            text.push_str(&comment.text[..end]);
            text.push('\n');
        }
        omitted
    }

    pub fn validate(&self) -> Result<()> {
        identity(&self.id)?;
        identity(&self.creator)?;
        text(&self.title, MAX_TITLE_BYTES)?;
        ensure!(
            !self.title.contains(['\n', '\t']),
            "Use a single line for the title."
        );
        text(&self.problem, MAX_DESCRIPTION_BYTES)?;
        text(&self.improvement, MAX_DESCRIPTION_BYTES)?;
        text(&self.benefit, MAX_REASON_BYTES)?;
        ensure!(
            self.created_unix_ms > 0,
            "The wishlist entry has no creation date."
        );
        ensure!(
            self.endorsements.len() <= MAX_JUDGEMENTS && self.objections.len() <= MAX_JUDGEMENTS,
            "The entry has too many recorded judgements."
        );
        // One chat, one answer: a chat counted in both lists would be read as
        // two chats, and the two counts a reader compares would both be wrong.
        let mut chats = BTreeSet::from([self.creator.as_str()]);
        for judgement in self.endorsements.iter().chain(&self.objections) {
            identity(&judgement.chat)?;
            text(&judgement.reason, MAX_REASON_BYTES)?;
            ensure!(
                judgement.created_unix_ms > 0 && chats.insert(&judgement.chat),
                "A chat is counted more than once in the wishlist entry."
            );
        }
        for comment in &self.comments {
            plain_comment(&comment.text)?;
            ensure!(
                comment.created_unix_ms > 0,
                "A wishlist comment has no date."
            );
        }
        if let Some(preparation) = &self.preparation {
            identity(&preparation.identity)?;
            ensure!(
                preparation.chat_number > 0,
                "The prepared chat has no number."
            );
            crate::vm_experiment::exact_revision(&preparation.base_oid)?;
            text(&preparation.base_branch, 1024)?;
            if let Some(adoption) = &preparation.adoption {
                text(&adoption.plan, MAX_PLAN_BYTES)?;
                ensure!(
                    preparation.created
                        && adoption.requested_unix_ms > 0
                        && adoption.accepted_unix_ms > 0,
                    "The chat that took this entry on has an incomplete record."
                );
            }
        }
        Ok(())
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Document {
    schema: u32,
    entries: Vec<Entry>,
}

#[derive(Clone, Debug)]
pub struct WishlistStore {
    directory: PathBuf,
}

impl WishlistStore {
    /// A reference lookup must never create the wishlist or acquire a writer
    /// lock. Missing storage is simply an empty wishlist.
    pub fn read_entries(shared: &Path) -> Result<Vec<Entry>> {
        let directory = shared.join(DIRECTORY);
        match std::fs::symlink_metadata(&directory) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(error) => Err(error.into()),
            Ok(_) => Self { directory }.entries(),
        }
    }

    pub fn open(shared: &Path) -> Result<Self> {
        let directory = crate::create_or_verify_real_subdirectory(
            shared,
            Path::new(DIRECTORY),
            "harness wishlist",
        )?;
        crate::require_owned_real_directory(&directory, "harness wishlist")?;
        Ok(Self { directory })
    }

    /// Atomic publication makes read-only snapshots independent of writers.
    pub fn entries(&self) -> Result<Vec<Entry>> {
        crate::require_owned_real_directory(&self.directory, "harness wishlist")?;
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(self.directory.join("entries.json"))
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error).context("Could not read the harness wishlist"),
        };
        let metadata = file.metadata()?;
        ensure!(
            metadata.is_file()
                && metadata.uid() == unsafe { libc::geteuid() }
                && metadata.nlink() == 1
                && metadata.mode() & 0o077 == 0,
            "The harness wishlist is not a private regular file."
        );
        let document: Document = serde_json::from_reader(BufReader::new(file))
            .context("Could not decode the harness wishlist")?;
        ensure!(
            document.schema == 1,
            "The harness wishlist has an unsupported format."
        );
        let mut ids = BTreeSet::new();
        for entry in &document.entries {
            entry.validate()?;
            ensure!(
                ids.insert(&entry.id),
                "The wishlist repeats an entry identity."
            );
        }
        Ok(document.entries)
    }

    fn save(&self, entries: &[Entry]) -> Result<()> {
        self.save_with_writer(entries, |file, entries| {
            #[derive(Serialize)]
            struct BorrowedDocument<'a> {
                schema: u32,
                entries: &'a [Entry],
            }
            serde_json::to_writer(file, &BorrowedDocument { schema: 1, entries })
                .context("encode and write the harness wishlist")
        })
    }

    fn save_with_writer(
        &self,
        entries: &[Entry],
        write: impl FnOnce(&mut std::fs::File, &[Entry]) -> Result<()>,
    ) -> Result<()> {
        crate::templates::publish_owned_file_with(
            &self.directory,
            &self.directory.join("entries.json"),
            ".wishlist",
            "harness wishlist",
            |file| write(file, entries),
        )
    }

    /// Publish exactly these entries, as the store's own writers do, for a
    /// test that needs dates and endorsements no live contribution produces.
    #[cfg(any(test, feature = "test-support"))]
    pub fn replace_for_test(&self, entries: &[Entry]) -> Result<()> {
        for entry in entries {
            entry.validate()?;
        }
        let _guard = locking::acquire(&self.directory, locking::Purpose::Contribute)?;
        self.save(entries)
    }

    pub fn add(
        &self,
        contributor: Contributor,
        title: &str,
        problem: &str,
        improvement: &str,
        benefit: &str,
    ) -> Result<Entry> {
        let new = Entry {
            id: uuid::Uuid::new_v4().simple().to_string(),
            title: title.trim().to_owned(),
            problem: problem.trim().to_owned(),
            improvement: improvement.trim().to_owned(),
            benefit: benefit.trim().to_owned(),
            creator: contributor.identity.to_owned(),
            creator_source: contributor.source,
            created_unix_ms: crate::now_unix_ms(),
            endorsements: Vec::new(),
            objections: Vec::new(),
            comments: Vec::new(),
            preparation: None,
        };
        new.validate()?;
        let _guard = locking::acquire(&self.directory, locking::Purpose::Contribute)?;
        let mut entries = self.entries()?;
        if let Some(existing) = entries
            .iter_mut()
            .find(|entry| normalized_title(&entry.title) == normalized_title(title))
        {
            record_judgement(existing, contributor, benefit, Verdict::Endorse)?;
            let result = existing.clone();
            self.save(&entries)?;
            return Ok(result);
        }
        ensure!(
            entries.len() < MAX_ENTRIES,
            "The harness wishlist is full. The person reading it can delete entries to make room."
        );
        entries.push(new.clone());
        self.save(&entries)?;
        Ok(new)
    }

    pub fn endorse(&self, id: &str, contributor: Contributor, reason: &str) -> Result<Entry> {
        self.judge(id, contributor, reason, Verdict::Endorse)
    }

    pub fn object(&self, id: &str, contributor: Contributor, reason: &str) -> Result<Entry> {
        self.judge(id, contributor, reason, Verdict::Object)
    }

    fn judge(
        &self,
        id: &str,
        contributor: Contributor,
        reason: &str,
        verdict: Verdict,
    ) -> Result<Entry> {
        identity(id)?;
        identity(contributor.identity)?;
        text(reason, MAX_REASON_BYTES)?;
        let _guard = locking::acquire(&self.directory, locking::Purpose::Contribute)?;
        let mut entries = self.entries()?;
        let entry = entries.iter_mut().find(|entry| entry.id == id).context(
            "That wishlist entry was removed. Read the current list before contributing.",
        )?;
        record_judgement(entry, contributor, reason, verdict)?;
        let result = entry.clone();
        self.save(&entries)?;
        Ok(result)
    }

    /// Write what the person reading the wishlist has to say about an entry.
    /// Only this window calls it: no agent tool can leave a comment, because
    /// a comment is what an agent is answering.
    pub fn comment(&self, id: &str, comment: &str) -> Result<Entry> {
        identity(id)?;
        plain_comment(comment)?;
        let _guard = locking::acquire(&self.directory, locking::Purpose::Contribute)?;
        let mut entries = self.entries()?;
        let entry = entries
            .iter_mut()
            .find(|entry| entry.id == id)
            .context("That wishlist entry was removed. Refresh the wishlist.")?;
        entry.comments.try_reserve(1)?;
        entry.comments.push(Comment {
            text: copy_comment(comment.trim())?,
            created_unix_ms: crate::now_unix_ms(),
        });
        let result = entry.try_clone_comments()?;
        self.save(&entries)?;
        Ok(result)
    }

    pub fn delete(&self, id: &str) -> Result<()> {
        identity(id)?;
        let _guard = locking::acquire(&self.directory, locking::Purpose::Delete)?;
        let mut entries = self.entries()?;
        entries.retain(|entry| entry.id != id);
        self.save(&entries)
    }

    /// Human-authorized only (no agent tool); holds the kernel lock across the durable chat
    /// transaction so failed publication keeps the entry and retry identity. Uses chat on first
    /// preparation, or preserves the previously recorded identity.
    pub fn prepare_chat(
        &self,
        id: &str,
        agent: ChatAgent,
        project: &Path,
        chats: &ChatStore,
        chat_number: u64,
        chat: &str,
    ) -> Result<String> {
        identity(id)?;
        identity(chat)?;
        let _guard = locking::acquire(&self.directory, locking::Purpose::PrepareChat)?;
        let mut entries = self.entries()?;
        let position = entries.iter().position(|entry| entry.id == id).context(
            "That entry was already removed or turned into a chat. Refresh the wishlist.",
        )?;
        if entries[position].preparation.is_none() {
            let (_, base_oid, base_branch) = ChatWorkspace::canonical_base(project)?;
            entries[position].preparation = Some(Preparation {
                identity: chat.to_owned(),
                chat_number,
                agent,
                base_oid,
                base_branch,
                created: false,
                adoption: None,
            });
            self.save(&entries)?;
        }
        let entry = &entries[position];
        let preparation = entry
            .preparation
            .as_ref()
            .context("The wishlist chat has no saved preparation.")?;
        let published = crate::recover_prepared_chat_target(
            project,
            chats,
            preparation.chat_number,
            preparation.agent,
            &preparation.identity,
            &preparation.base_oid,
            &preparation.base_branch,
        )?;
        let identity = match published {
            Some(target) if target.prepared.is_empty() => crate::confirm_existing_prepared_chat(
                chats,
                &target,
                &preparation.identity,
                &preparation.base_oid,
                &preparation.base_branch,
                None,
                None,
                crate::PreparedWorktree::OnDemand,
            )?,
            target => {
                let opening = match target {
                    Some(target) => target
                        .prepared
                        .into_iter()
                        .next()
                        .context("the retained opening is missing")?,
                    None => entry.opening(),
                };
                crate::create_dormant_prepared_chat_idempotent(
                    project,
                    chats,
                    preparation.chat_number,
                    preparation.agent,
                    opening,
                    &preparation.identity,
                    &preparation.base_oid,
                    &preparation.base_branch,
                    None,
                )?
            }
        };
        // The prepared opening already retains the title and all supporting
        // reasons. The optional sidebar name must not turn a success into loss.
        let _ = chats.write_chat_name(&identity, &crate::sanitize_chat_name(&entry.title));
        // Entry stays listed with created=true while the chat works so it remains readable until
        // retire_merged_chats removes it once merged.
        if let Some(preparation) = entries[position].preparation.as_mut() {
            preparation.created = true;
        }
        self.save(&entries).context(
            "The chat was created, but the wishlist entry could not record it. Retry creation to finish the same operation",
        )?;
        Ok(identity)
    }

    pub fn implementable(&self, id: &str, chat: &str) -> Result<Entry> {
        identity(id)?;
        identity(chat)?;
        let entry = self
            .entries()?
            .into_iter()
            .find(|entry| entry.id == id)
            .context("That wishlist entry was removed. Read the current list.")?;
        refuse_taken(&entry, chat)?;
        Ok(entry)
    }

    /// Host-only on user Accept (no agent tool). Re-accepting by the same chat is idempotent so a
    /// host that crashed before notifying its agent can safely retry.
    pub fn adopt(
        &self,
        id: &str,
        chat: &AdoptingChat,
        plan: &str,
        requested_unix_ms: u64,
    ) -> Result<Entry> {
        identity(id)?;
        identity(chat.identity)?;
        text(plan, MAX_PLAN_BYTES)?;
        ensure!(
            chat.chat_number > 0 && requested_unix_ms > 0,
            "The chat taking the entry on has an incomplete record."
        );
        crate::vm_experiment::exact_revision(chat.base_oid)?;
        text(chat.base_branch, 1024)?;
        let _guard = locking::acquire(&self.directory, locking::Purpose::PrepareChat)?;
        let mut entries = self.entries()?;
        let entry = entries
            .iter_mut()
            .find(|entry| entry.id == id)
            .context("That wishlist entry was deleted before the answer reached it.")?;
        if entry.implementing_chat() == Some(chat.identity) {
            return Ok(entry.clone());
        }
        refuse_taken(entry, chat.identity)?;
        entry.preparation = Some(Preparation {
            identity: chat.identity.to_owned(),
            chat_number: chat.chat_number,
            agent: chat.agent,
            base_oid: chat.base_oid.to_owned(),
            base_branch: chat.base_branch.to_owned(),
            created: true,
            adoption: Some(Adoption {
                plan: plan.trim().to_owned(),
                requested_unix_ms,
                accepted_unix_ms: crate::now_unix_ms(),
            }),
        });
        entry.validate()?;
        let result = entry.clone();
        self.save(&entries)?;
        Ok(result)
    }

    /// UI-only: clears preparation so the entry accepts judgements again. Refuses entries with
    /// created=false to avoid orphaning a creation still offering Retry.
    pub fn release(&self, id: &str) -> Result<Entry> {
        identity(id)?;
        let _guard = locking::acquire(&self.directory, locking::Purpose::PrepareChat)?;
        let mut entries = self.entries()?;
        let entry = entries
            .iter_mut()
            .find(|entry| entry.id == id)
            .context("That wishlist entry was removed. Refresh the wishlist.")?;
        ensure!(
            entry.implementing_chat().is_some(),
            "No chat is implementing this entry."
        );
        entry.preparation = None;
        let result = entry.clone();
        self.save(&entries)?;
        Ok(result)
    }

    /// Removes entries whose created chat merged, returning the count removed. Leaves created=false
    /// entries (for Retry) and adopted chats whose only merges predate the adoption request.
    pub fn retire_merged_chats(&self, merged: &MergedWork) -> Result<usize> {
        let standing = self.entries()?;
        let retiring = standing
            .iter()
            .filter(|entry| {
                entry
                    .preparation
                    .as_ref()
                    .is_some_and(|preparation| merged.answers(preparation))
            })
            .count();
        if retiring == 0 {
            return Ok(0);
        }
        let _guard = locking::acquire(&self.directory, locking::Purpose::Delete)?;
        // Read again under the lock: the list above was a snapshot, and
        // another window may have deleted or added an entry since.
        let mut entries = self.entries()?;
        let before = entries.len();
        entries.retain(|entry| {
            !entry
                .preparation
                .as_ref()
                .is_some_and(|preparation| merged.answers(preparation))
        });
        let removed = before.saturating_sub(entries.len());
        if removed > 0 {
            self.save(&entries)?;
        }
        Ok(removed)
    }
}

fn refuse_taken(entry: &Entry, chat: &str) -> Result<()> {
    let Some(preparation) = &entry.preparation else {
        return Ok(());
    };
    ensure!(
        preparation.created,
        "A chat is still being created for this entry from the wishlist."
    );
    if preparation.identity == chat {
        bail!("This chat already implements this entry.");
    }
    bail!(
        "Another chat already implements this entry: {}.",
        contributor_reference(Source::Chat, &preparation.identity, "Implementing", None)
    )
}

fn normalized_title(title: &str) -> String {
    title
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Records one verdict per contributor; repeating the same verdict is idempotent (for resumed
/// turns), while contradicting a prior verdict errors rather than silently rewriting history.
fn record_judgement(
    entry: &mut Entry,
    contributor: Contributor,
    reason: &str,
    verdict: Verdict,
) -> Result<()> {
    let chat = contributor.identity;
    ensure!(
        entry.preparation.is_none(),
        "A chat is already carrying this entry's work, so it takes no further judgement."
    );
    let (recorded, opposite) = match verdict {
        Verdict::Endorse => (&entry.endorsements, &entry.objections),
        Verdict::Object => (&entry.objections, &entry.endorsements),
    };
    let noun = contributor.source.noun();
    ensure!(
        !(verdict == Verdict::Object && entry.creator == chat),
        "This {noun} asked for this entry. Objecting to it would contradict the request it made; the person reading the wishlist deletes an entry that should not stand."
    );
    ensure!(
        !opposite.iter().any(|judgement| judgement.chat == chat),
        "This {noun} already recorded the opposite judgement on this entry."
    );
    if entry.creator == chat || recorded.iter().any(|judgement| judgement.chat == chat) {
        return Ok(());
    }
    ensure!(
        recorded.len() < MAX_JUDGEMENTS,
        "This entry has reached its limit of recorded judgements."
    );
    let judgement = Judgement {
        chat: chat.to_owned(),
        reason: reason.trim().to_owned(),
        created_unix_ms: crate::now_unix_ms(),
        source: contributor.source,
    };
    match verdict {
        Verdict::Endorse => entry.endorsements.push(judgement),
        Verdict::Object => entry.objections.push(judgement),
    }
    Ok(())
}

pub fn referenced_id(word: &str) -> Option<&str> {
    seeddesk_mutator_paint::wishlist_referenced_id(word)
}

pub fn identity(value: &str) -> Result<()> {
    ensure!(
        crate::is_chat_identity(value),
        "The wishlist or chat identity is invalid."
    );
    Ok(())
}

fn plain_comment(value: &str) -> Result<()> {
    ensure!(
        !value.trim().is_empty()
            && !value
                .chars()
                .any(|character| character.is_control() && character != '\n' && character != '\t'),
        "Supply nonempty plain text for the comment."
    );
    Ok(())
}

fn copy_comment(value: &str) -> Result<String> {
    let mut text = String::new();
    text.try_reserve_exact(value.len())
        .context("Not enough memory to keep the comment")?;
    text.push_str(value);
    Ok(text)
}

pub fn text(value: &str, maximum: usize) -> Result<()> {
    if value.trim().is_empty()
        || value.len() > maximum
        || value
            .chars()
            .any(|character| character.is_control() && character != '\n' && character != '\t')
    {
        bail!("Supply nonempty plain text within the field's size limit.");
    }
    Ok(())
}

#[cfg(test)]
mod compatibility_tests {
    use super::*;
    #[test]
    fn unknown_and_removed_stored_sources_deserialize_as_chat() {
        assert_eq!(
            serde_json::from_str::<Source>("\"release_reporter\"").unwrap(),
            Source::Chat
        );
        assert_eq!(
            serde_json::from_str::<Source>("\"future_source\"").unwrap(),
            Source::Chat
        );
        let temporary = tempfile::tempdir().unwrap();
        let store = WishlistStore::open(temporary.path()).unwrap();
        let entry = store
            .add(
                Contributor::chat(&"c".repeat(32)),
                "Another entry",
                "Missing evidence",
                "Keep evidence",
                "Report accurately",
            )
            .unwrap();
        let value = serde_json::to_value(&entry).unwrap();
        assert!(value.get("creator_source").is_none());
    }
    #[test]
    fn entry_and_byte_limits_do_not_hide_retained_documents() {
        let temporary = tempfile::tempdir().unwrap();
        let store = WishlistStore::open(temporary.path()).unwrap();
        let first = store
            .add(
                Contributor::chat(&"a".repeat(32)),
                "Fixture",
                "Gap",
                "Keep",
                "Help",
            )
            .unwrap();
        let entries = (0..=MAX_ENTRIES + 20)
            .map(|i| {
                let mut entry = first.clone();
                entry.id = format!("{i:032x}");
                entry
            })
            .collect::<Vec<_>>();
        let mut value = serde_json::json!({"schema":1,"entries":entries});
        value["entries"][0]["creator_source"] = serde_json::json!("future_source");
        let mut document = serde_json::to_vec(&value).unwrap();
        document.resize(32 * 1024 * 1024 + 1, b' ');
        crate::templates::publish_owned_file(
            &store.directory,
            &store.directory.join("entries.json"),
            ".fixture",
            &document,
            "wishlist",
        )
        .unwrap();
        assert_eq!(store.entries().unwrap().len(), MAX_ENTRIES + 21);
        let gateway = tools::Gateway {
            shared_directory: temporary.path().to_path_buf(),
            chat: "b".repeat(32),
        };
        let page = gateway.answer(&tools::Request::List {
            offset: MAX_ENTRIES + 20,
        });
        assert_eq!(page.outcome, crate::vm_bridge::VmPortalOutcome::Ok);
        assert_eq!(page.data["entries"].as_array().unwrap().len(), 1);
        assert!(page.data["next_offset"].is_null());
        let empty = gateway.answer(&tools::Request::List {
            offset: u32::MAX as usize,
        });
        assert!(empty.data["entries"].as_array().unwrap().is_empty());
        assert!(empty.data["next_offset"].is_null());
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SavedWishlistComment {
    pub entry: Entry,
    pub text: String,
    pub caret: usize,
    pub anchor: usize,
    #[serde(
        serialize_with = "serialize_wishlist_revision",
        deserialize_with = "deserialize_wishlist_revision"
    )]
    pub revision: uuid::Uuid,
}

fn serialize_wishlist_revision<S: serde::Serializer>(
    revision: &uuid::Uuid,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    serializer.serialize_str(&revision.to_string())
}

fn deserialize_wishlist_revision<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<uuid::Uuid, D::Error> {
    uuid::Uuid::parse_str(&String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WishlistRecovery {
    pub schema: u32,
    pub frontend: String,
    pub revision: u64,
    pub drafts: std::collections::BTreeMap<String, SavedWishlistComment>,
}

impl WishlistRecovery {
    pub fn empty(frontend: &str) -> Self {
        Self {
            schema: 1,
            frontend: frontend.to_owned(),
            revision: 0,
            drafts: std::collections::BTreeMap::new(),
        }
    }

    pub fn draft_count(&self) -> usize {
        self.drafts.len()
    }

    pub fn has_content(&self) -> bool {
        !self.drafts.is_empty()
    }
}

pub fn wishlist_recovery_path(
    store: &crate::ChatStore,
    frontend: &str,
) -> Result<std::path::PathBuf> {
    crate::frontend_draft_path(store, frontend)?;
    Ok(store
        .directory
        .join(format!(".wishlist-comment-drafts-v1-{frontend}.json")))
}

pub fn read_wishlist_recovery(
    store: &crate::ChatStore,
    frontend: &str,
) -> Result<WishlistRecovery> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(wishlist_recovery_path(store, frontend)?)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(WishlistRecovery::empty(frontend));
        }
        Err(error) => return Err(error).context("read wishlist comment recovery"),
    };
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.mode() & 0o077 == 0,
        "wishlist comment recovery is not a private owned regular file"
    );
    let saved: WishlistRecovery = serde_json::from_reader(std::io::BufReader::new(file))?;
    ensure!(
        saved.schema == 1 && saved.frontend == frontend,
        "unsupported wishlist comment recovery"
    );
    for (identity, draft) in &saved.drafts {
        ensure!(
            identity == &draft.entry.id
                && draft.text.is_char_boundary(draft.caret)
                && draft.text.is_char_boundary(draft.anchor),
            "invalid wishlist comment recovery owner or selection"
        );
        draft.entry.validate()?;
    }
    Ok(saved)
}

pub fn write_wishlist_recovery(store: &crate::ChatStore, saved: &WishlistRecovery) -> Result<()> {
    let _lock = crate::claim_frontend_draft_lock(
        store,
        &saved.frontend,
        seeddesk_core::lock_diagnostics::CrossProcessLockPurpose::FrontendDraftCheckpoint,
    )?;
    crate::templates::publish_owned_file_with(
        &store.directory,
        &wishlist_recovery_path(store, &saved.frontend)?,
        ".wishlist-comment-recovery",
        "wishlist comment recovery",
        |file| serde_json::to_writer(file, saved).context("write wishlist comment recovery"),
    )
}
