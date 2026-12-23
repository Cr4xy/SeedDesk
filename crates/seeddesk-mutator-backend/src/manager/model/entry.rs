use super::super::limits::{
    MANAGER_ENTRY_CHILD_LIMIT, MANAGER_ENTRY_RETAINED_BYTES, MANAGER_ENTRY_SEGMENT_LIMIT,
};
use super::super::presentation::{manager_display_title, ProposalNames, ProposalSubject};
use seeddesk_locale::messages::OwnedMessage;
use seeddesk_ui::text_edit::{LineSelection, TextPosition};
use std::{borrow::Cow, collections::VecDeque, mem, path::PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManagerNote {
    pub timestamp: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManagerChild {
    pub stream_id: String,
    pub label: String,
    pub label_source: Option<OwnedMessage>,
    pub output_path: PathBuf,
    pub finished: bool,
    /// Newest lines received by sequence number; stands in until the full log at `output_path` can
    /// be read.
    pub lines: VecDeque<(u64, String)>,
    /// The last line of this child this window has taken in, including the
    /// lines the bounded window above has since dropped.
    pub highest_sequence: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ManagerSegment {
    Note(ManagerNote),
    Child(ManagerChild),
}

impl ManagerSegment {
    pub fn retained_bytes(&self) -> usize {
        match self {
            Self::Note(note) => note.timestamp.len().saturating_add(note.text.len()),
            Self::Child(child) => child
                .lines
                .iter()
                .fold(
                    child
                        .stream_id
                        .len()
                        .saturating_add(child.label.len())
                        .saturating_add(
                            child
                                .label_source
                                .as_ref()
                                .map_or(0, OwnedMessage::retained_bytes),
                        )
                        .saturating_add(child.output_path.as_os_str().len()),
                    |total, (_, line)| total.saturating_add(line.len()),
                )
                // Charge `capacity()` rather than visible text bytes: empty `(u64, String)` slots
                // and `VecDeque` spare capacity retain heap, preventing peers from hiding memory
                // use.
                .saturating_add(
                    child
                        .lines
                        .capacity()
                        .saturating_mul(mem::size_of::<(u64, String)>()),
                ),
        }
    }

    fn removable(&self) -> bool {
        !matches!(self, Self::Child(child) if !child.finished)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManagerOutcome {
    Unreported,
    Succeeded,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManagerEntryKind {
    Episode,
    Milestone { event_id: u64 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManagerEntry {
    /// Stable unique key across list growth and oldest-entry eviction so an opened entry stays
    /// bound to the same item.
    pub key: u64,
    pub kind: ManagerEntryKind,
    pub title: String,
    pub title_source: Option<OwnedMessage>,
    /// The proposal this entry records something about, which titles its
    /// row by that proposal's chat; the proposal's number stays in its body.
    pub proposal: Option<ProposalSubject>,
    pub timestamp_unix_ms: u64,
    pub timestamp: String,
    pub outcome: ManagerOutcome,
    pub running: bool,
    pub body: Vec<ManagerSegment>,
    /// Everything the body has held, including the lines its bounded live
    /// window has since dropped, so a row can say how much waits behind it.
    pub lines: usize,
}

impl ManagerEntry {
    pub(super) fn trim_retained_body(&mut self) {
        loop {
            let children = self
                .body
                .iter()
                .filter(|segment| matches!(segment, ManagerSegment::Child(_)))
                .count();
            let bytes = self
                .body
                .iter()
                .map(ManagerSegment::retained_bytes)
                .sum::<usize>();
            if children <= MANAGER_ENTRY_CHILD_LIMIT
                && self.body.len() <= MANAGER_ENTRY_SEGMENT_LIMIT
                && bytes <= MANAGER_ENTRY_RETAINED_BYTES
            {
                break;
            }
            // Fall back to evicting the oldest unfinished child so unclosed streams cannot bypass
            // byte limits.
            let position = self
                .body
                .iter()
                .position(ManagerSegment::removable)
                .or_else(|| (!self.body.is_empty()).then_some(0));
            let Some(position) = position else {
                break;
            };
            self.body.remove(position);
        }
    }

    pub fn retained_bytes(&self) -> usize {
        self.title
            .len()
            .saturating_add(
                self.title_source
                    .as_ref()
                    .map_or(0, OwnedMessage::retained_bytes),
            )
            .saturating_add(
                self.proposal
                    .as_ref()
                    .map_or(0, ProposalSubject::retained_bytes),
            )
            .saturating_add(self.timestamp.len())
            .saturating_add(
                self.body
                    .capacity()
                    .saturating_mul(mem::size_of::<ManagerSegment>()),
            )
            .saturating_add(
                self.body
                    .iter()
                    .map(ManagerSegment::retained_bytes)
                    .sum::<usize>(),
            )
    }

    pub fn display_title(&self, names: &ProposalNames<'_>) -> String {
        display_title(
            &self.title,
            self.title_source.as_ref(),
            self.proposal.as_ref(),
            names,
        )
    }

    /// Newest line with proposal names resolved, or `None` for a proposal's own row because its
    /// title already covers it and its number stays in the body.
    pub fn row_tail(&self, names: &ProposalNames<'_>) -> Option<Cow<'_, str>> {
        if self.proposal.is_some() {
            return None;
        }
        self.latest_line().map(|line| names.named_in(line))
    }

    pub fn latest_line(&self) -> Option<&str> {
        self.body.iter().rev().find_map(|segment| match segment {
            ManagerSegment::Note(note) => {
                note.text.lines().rev().find(|line| !line.trim().is_empty())
            }
            ManagerSegment::Child(child) => child
                .lines
                .iter()
                .rev()
                .map(|(_, text)| text.as_str())
                .find(|line| !line.trim().is_empty()),
        })
    }

    pub fn child(&self, stream_id: &str) -> Option<&ManagerChild> {
        self.body.iter().rev().find_map(|segment| match segment {
            ManagerSegment::Child(child) if child.stream_id == stream_id => Some(child),
            _ => None,
        })
    }

    pub fn running_child(&self) -> Option<&ManagerChild> {
        self.body.iter().rev().find_map(|segment| match segment {
            ManagerSegment::Child(child) if !child.finished => Some(child),
            _ => None,
        })
    }

    pub fn holds_a_child(&self) -> bool {
        self.body
            .iter()
            .any(|segment| matches!(segment, ManagerSegment::Child(_)))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManagerDetailScroll {
    Tail,
    At(TextPosition),
}
impl From<usize> for ManagerDetailScroll {
    fn from(line: usize) -> Self {
        if line == usize::MAX {
            Self::Tail
        } else {
            Self::At(TextPosition { line, byte: 0 })
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManagerDetailMode {
    Live,
    Held,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ManagerWrappedRows {
    pub key: Option<(u64, i32, u32, usize, u8, Option<u64>)>,
    pub counts: Vec<usize>,
}

/// Opened entry snapshot held as an independent copy (not a list position) so new arrivals and
/// oldest-entry eviction cannot shift or replace text being read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManagerEntryDetail {
    pub key: u64,
    pub title: String,
    pub title_source: Option<OwnedMessage>,
    pub proposal: Option<ProposalSubject>,
    /// The line under the heading naming when this happened, how it went, and
    /// how much of it there is.
    pub identity: String,
    pub identity_facts: Option<ManagerIdentity>,
    pub lines: Vec<String>,
    /// The source position at the top of the visual-row window, or the
    /// last screenful. A held view keeps its source text immutable.
    pub scroll: ManagerDetailScroll,
    pub mode: ManagerDetailMode,
    pub newer_output: bool,
    pub refresh_on_follow: bool,
    pub content_revision: u64,
    pub wrapped_rows: std::cell::RefCell<ManagerWrappedRows>,
    /// The child whose output is still joining this text, and the last line of
    /// it that has, so an entry opened while its child runs keeps up with it.
    pub following: Option<(String, u64)>,
    /// Mouse selection in logical entry lines (not wrapped visual rows) so scrolling and
    /// re-wrapping preserve it; cleared whenever the underlying text changes.
    pub selection: Option<LineSelection>,
}

impl ManagerEntryDetail {
    pub fn display_title(&self, names: &ProposalNames<'_>) -> String {
        display_title(
            &self.title,
            self.title_source.as_ref(),
            self.proposal.as_ref(),
            names,
        )
    }
}

fn display_title(
    title: &str,
    source: Option<&OwnedMessage>,
    proposal: Option<&ProposalSubject>,
    names: &ProposalNames<'_>,
) -> String {
    match proposal {
        Some(proposal) => proposal.title(names),
        None => manager_display_title(title, source),
    }
}

/// Fallback episode title for replayed history recorded before the oldest retained phase change.
pub const MANAGER_UNNAMED_EPISODE: &str = "Merge manager";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManagerIdentity {
    pub timestamp: String,
    pub kind: ManagerEntryKind,
    pub outcome: ManagerOutcome,
    pub running: bool,
    pub lines: usize,
}
impl ManagerIdentity {
    pub fn of(entry: &ManagerEntry) -> Self {
        Self {
            timestamp: entry.timestamp.clone(),
            kind: entry.kind,
            outcome: entry.outcome,
            running: entry.running,
            lines: entry.lines,
        }
    }
}
