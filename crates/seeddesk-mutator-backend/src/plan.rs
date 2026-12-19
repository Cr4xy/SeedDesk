//! Host-owned plan (`store/plan.rs`) using monotonic, never-reused `A`/`A1` IDs; host verifies
//! evidence commits are on-branch and bound children belong to this chat. Bound items follow
//! `ChildView` status automatically, and the trailing Finish section comes from
//! `finish::FinishFacts`.

use std::collections::BTreeSet;

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};

pub mod finish;
pub mod render;
#[cfg(test)]
mod tests;
pub mod tools;

/// The record's own version. A record of another version is unreadable,
/// never half-understood.
pub const PLAN_SCHEMA: u32 = 1;
pub const MAX_TITLE_BYTES: usize = 200;
pub const MAX_DETAIL_BYTES: usize = 2048;
pub const MAX_NOTE_BYTES: usize = 512;
/// Far above any plan a person would read, and still a record small enough
/// to rewrite whole on every change.
pub const MAX_SECTIONS: usize = 52;
pub const MAX_ITEMS: usize = 300;
pub const MAX_DEPENDENCIES: usize = 16;
/// How many status changes each item remembers, newest kept.
pub const MAX_ITEM_HISTORY: usize = 12;
/// The most changes one `plan_update` call may carry, counting every entry
/// of every list.
pub const MAX_CHANGES_PER_CALL: usize = 200;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    #[default]
    Todo,
    Doing,
    Done,
    Blocked,
    Dropped,
}

impl Status {
    pub const fn key(self) -> &'static str {
        match self {
            Self::Todo => "todo",
            Self::Doing => "doing",
            Self::Done => "done",
            Self::Blocked => "blocked",
            Self::Dropped => "dropped",
        }
    }

    pub const fn is_open(self) -> bool {
        matches!(self, Self::Todo | Self::Doing | Self::Blocked)
    }
}

/// What a section is: a phase of this chat's own work, or a wave of child
/// chats a coordinator starts together.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SectionKind {
    #[default]
    Phase,
    Wave,
}

impl SectionKind {
    pub fn from_key(key: &str) -> Option<Self> {
        match key {
            "phase" => Some(Self::Phase),
            "wave" => Some(Self::Wave),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    pub at_unix_ms: u64,
    pub status: Status,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Item {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
    #[serde(default)]
    pub status: Status,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
    /// A commit the agent named as the item's evidence, which the host found
    /// on the chat's branch when the item was ticked: the Mutator's word,
    /// where the tick alone is the agent's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// The child chat doing this item, which the host found this chat had
    /// started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<String>,
    pub added_unix_ms: u64,
    pub changed_unix_ms: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<Change>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Section {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub kind: SectionKind,
    /// Display-only predecessor hint; not enforced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
    pub items: Vec<Item>,
    /// How many item names this section has handed out, so a name is never
    /// handed out twice.
    pub items_named: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub schema: u32,
    /// Successful mutations, independent of the clock. Older records start
    /// at zero; refusals never advance it.
    #[serde(default)]
    pub revision: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    pub sections: Vec<Section>,
    pub sections_named: u32,
    pub created_unix_ms: u64,
    pub updated_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewSection {
    pub title: String,
    pub kind: SectionKind,
    pub after: Option<String>,
    pub items: Vec<NewItem>,
}

/// An item an update adds. `section` is left empty for an item listed inside
/// a new section.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NewItem {
    pub section: String,
    pub title: String,
    pub detail: String,
    pub status: Status,
    pub place: Place,
    pub depends_on: Vec<String>,
    pub child: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Place {
    #[default]
    End,
    After(String),
    Before(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Edit {
    pub id: String,
    pub title: Option<String>,
    pub detail: Option<String>,
    pub depends_on: Option<Vec<String>>,
    /// `Some(None)` unbinds the item from its child chat.
    pub child: Option<Option<String>>,
    pub kind: Option<SectionKind>,
    /// `Some(None)` clears a section's predecessor.
    pub after: Option<Option<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Move {
    pub id: String,
    pub section: Option<String>,
    pub place: Place,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Mark {
    pub id: String,
    pub note: String,
    /// Only for `done`: the commit that shows it, which the host checks.
    pub commit: Option<String>,
}

/// One `plan_update` call: everything it changes, applied together or not at
/// all, in the order the fields are listed here.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlanUpdate {
    pub title: Option<String>,
    pub sections: Vec<NewSection>,
    pub add: Vec<NewItem>,
    pub edit: Vec<Edit>,
    pub moves: Vec<Move>,
    pub reopen: Vec<Mark>,
    pub start: Vec<Mark>,
    pub block: Vec<Mark>,
    pub drop: Vec<Mark>,
    pub done: Vec<Mark>,
}

/// The names actually touched by an atomic mutation, including names the
/// host just assigned. No retained item content belongs in this receipt.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlanChanges {
    pub messages: Vec<String>,
    pub sections: BTreeSet<String>,
    pub items: BTreeSet<String>,
    pub title: bool,
    pub count: usize,
}

impl PlanChanges {
    fn touch(&mut self, plan: &Plan, id: &str) {
        let id = normalize_name(id);
        if let Some((section, _)) = plan.items().find(|(_, item)| item.id == id) {
            self.sections.insert(section.id.clone());
            self.items.insert(id);
        } else if plan.section_index(&id).is_some() {
            self.sections.insert(id);
        }
    }
}

impl PlanUpdate {
    pub fn change_count(&self) -> usize {
        usize::from(self.title.is_some())
            + self
                .sections
                .iter()
                .map(|section| 1 + section.items.len())
                .sum::<usize>()
            + self.add.len()
            + self.edit.len()
            + self.moves.len()
            + self.reopen.len()
            + self.start.len()
            + self.block.len()
            + self.drop.len()
            + self.done.len()
    }

    pub fn evidence_commits(&self) -> BTreeSet<&str> {
        self.done
            .iter()
            .filter_map(|mark| mark.commit.as_deref())
            .collect()
    }

    pub fn bound_children(&self) -> BTreeSet<&str> {
        self.sections
            .iter()
            .flat_map(|section| section.items.iter())
            .chain(self.add.iter())
            .filter_map(|item| item.child.as_deref())
            .chain(
                self.edit
                    .iter()
                    .filter_map(|edit| edit.child.as_ref().and_then(Option::as_deref)),
            )
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChildStanding {
    /// Its coordinator's record names it and it has reported nothing that
    /// is still waiting.
    Working,
    /// It reported a commit that is not in its coordinator's branch yet.
    Reported,
    /// It completed a findings-only review with nothing to merge.
    Reviewed,
    /// Its latest report is in its coordinator's branch.
    Merged,
    /// Its final self-landing report landed on canonical.
    Landed,
    /// It was archived before any of its work reached its coordinator.
    ArchivedUnmerged,
    /// No record of it could be read.
    Unknown,
}

impl ChildStanding {
    /// Single source of truth for bound-child standing across `plan_read` and all UI views (cards,
    /// rows, whole plan) so readers never disagree.
    pub fn of(
        setting: Option<&crate::ChildSetting>,
        report: Option<&crate::ChildReport>,
        archived: bool,
        landed: bool,
    ) -> Self {
        match (setting, report) {
            (None, _) => Self::Unknown,
            (Some(_), Some(report)) if report.is_findings_only() => Self::Reviewed,
            (Some(setting), Some(report)) if report.is_integrated(setting) => Self::Merged,
            (Some(setting), Some(report))
                if setting.lands_itself && !report.interim && report.commit.is_some() && landed =>
            {
                Self::Landed
            }
            (Some(_), Some(_)) => Self::Reported,
            (Some(_), None) if archived => Self::ArchivedUnmerged,
            (Some(_), None) => Self::Working,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChildView {
    pub standing: ChildStanding,
    /// The person wrote into it, which took it out of its coordinator's
    /// control.
    pub taken_over: bool,
    /// Timestamp of the report underlying the child's standing; recorded separately because child
    /// reports do not touch the bound item's own history.
    pub reported_unix_ms: Option<u64>,
    pub plan: Option<PlanSummary>,
}

impl ChildView {
    pub fn of(
        setting: Option<&crate::ChildSetting>,
        report: Option<&crate::ChildReport>,
        archived: bool,
        landed: bool,
        plan: Option<PlanSummary>,
    ) -> Self {
        Self {
            standing: ChildStanding::of(setting, report, archived, landed),
            taken_over: setting.is_some_and(crate::ChildSetting::is_taken_over),
            reported_unix_ms: setting.and(report).map(|report| report.reported_unix_ms),
            plan,
        }
    }
}

pub fn effective_status(item: &Item, child: Option<&ChildView>) -> Status {
    match (item.status, child.map(|child| &child.standing)) {
        (Status::Done | Status::Blocked | Status::Dropped, _)
        | (_, None | Some(ChildStanding::Unknown)) => item.status,
        (_, Some(ChildStanding::Merged | ChildStanding::Landed | ChildStanding::Reviewed)) => {
            Status::Done
        }
        (_, Some(ChildStanding::Working | ChildStanding::Reported)) => Status::Doing,
        (_, Some(ChildStanding::ArchivedUnmerged)) => Status::Blocked,
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanSummary {
    pub done: usize,
    /// Every item that is not dropped.
    pub total: usize,
    pub blocked: usize,
    /// The first item being worked on, else the first one left to do.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current: Option<CurrentItem>,
    pub updated_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CurrentItem {
    pub id: String,
    pub title: String,
    /// Being worked on, rather than only the next one left.
    pub doing: bool,
}

impl PlanSummary {
    pub fn line(&self) -> String {
        let mut line = format!("{}/{}", self.done, self.total);
        if let Some(current) = &self.current {
            line.push_str(if current.doing {
                " · now "
            } else {
                " · next "
            });
            line.push_str(&current.id);
            line.push(' ');
            line.push_str(&current.title);
        } else if self.total > 0 && self.done == self.total {
            line.push_str(" · all done");
        }
        if self.blocked > 0 {
            line.push_str(&format!(" · {} blocked", self.blocked));
        }
        line
    }
}

/// The section letters in order: `A` to `Z`, then `AA`, `AB`, ….
pub fn section_name(index: u32) -> String {
    let mut index = u64::from(index) + 1;
    let mut letters = Vec::new();
    while index > 0 {
        index -= 1;
        letters.push(char::from(b'A' + (index % 26) as u8));
        index /= 26;
    }
    letters.iter().rev().collect()
}

pub fn normalize_name(name: &str) -> String {
    name.trim().to_ascii_uppercase()
}

fn one_line(text: &str, what: &str, maximum: usize) -> Result<String> {
    let text = text.trim();
    ensure!(!text.is_empty(), "{what} must not be empty");
    ensure!(
        !text.contains('\n') && !text.contains('\r'),
        "{what} is one line; put the rest in detail"
    );
    ensure!(
        text.len() <= maximum,
        "{what} takes at most {maximum} bytes"
    );
    Ok(text.to_owned())
}

fn bounded(text: &str, what: &str, maximum: usize) -> Result<String> {
    let text = text.trim();
    ensure!(
        text.len() <= maximum,
        "{what} takes at most {maximum} bytes"
    );
    Ok(text.to_owned())
}

fn is_commit(commit: &str) -> bool {
    matches!(commit.len(), 40 | 64)
        && commit
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub struct Checked<'a> {
    pub now_unix_ms: u64,
    pub is_own_child: &'a dyn Fn(&str) -> bool,
    pub is_on_branch: &'a dyn Fn(&str) -> bool,
}

impl Plan {
    pub fn new(now_unix_ms: u64) -> Self {
        Self {
            schema: PLAN_SCHEMA,
            revision: 0,
            title: String::new(),
            sections: Vec::new(),
            sections_named: 0,
            created_unix_ms: now_unix_ms,
            updated_unix_ms: now_unix_ms,
        }
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.schema == PLAN_SCHEMA,
            "this plan was written in another format ({})",
            self.schema
        );
        ensure!(self.sections.len() <= MAX_SECTIONS, "too many sections");
        ensure!(self.item_count() <= MAX_ITEMS, "too many items");
        let mut names = BTreeSet::new();
        for section in &self.sections {
            ensure!(names.insert(section.id.as_str()), "a section name repeats");
            for item in &section.items {
                ensure!(names.insert(item.id.as_str()), "an item name repeats");
                ensure!(
                    item.title.len() <= MAX_TITLE_BYTES
                        && item.detail.len() <= MAX_DETAIL_BYTES
                        && item.note.len() <= MAX_NOTE_BYTES
                        && item.history.len() <= MAX_ITEM_HISTORY
                        && item.depends_on.len() <= MAX_DEPENDENCIES,
                    "item {} exceeds its bounds",
                    item.id
                );
                if let Some(child) = &item.child {
                    ensure!(
                        crate::is_chat_identity(child),
                        "item {} names no chat",
                        item.id
                    );
                }
                if let Some(commit) = &item.commit {
                    ensure!(is_commit(commit), "item {} names no commit", item.id);
                }
            }
        }
        Ok(())
    }

    pub fn item_count(&self) -> usize {
        self.sections
            .iter()
            .map(|section| section.items.len())
            .sum()
    }

    pub fn items(&self) -> impl Iterator<Item = (&Section, &Item)> {
        self.sections
            .iter()
            .flat_map(|section| section.items.iter().map(move |item| (section, item)))
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn item(&self, id: &str) -> Option<&Item> {
        let id = normalize_name(id);
        self.items()
            .map(|(_, item)| item)
            .find(|item| item.id == id)
    }

    fn locate(&self, id: &str) -> Option<(usize, usize)> {
        self.sections
            .iter()
            .enumerate()
            .find_map(|(section, items)| {
                items
                    .items
                    .iter()
                    .position(|item| item.id == id)
                    .map(|item| (section, item))
            })
    }

    fn section_index(&self, id: &str) -> Option<usize> {
        self.sections.iter().position(|section| section.id == id)
    }

    pub fn summary(&self, child: &dyn Fn(&str) -> Option<ChildView>) -> PlanSummary {
        let mut summary = PlanSummary {
            done: 0,
            total: 0,
            blocked: 0,
            current: None,
            updated_unix_ms: self.updated_unix_ms,
        };
        let mut next = None;
        for (_, item) in self.items() {
            let view = item.child.as_deref().and_then(child);
            match effective_status(item, view.as_ref()) {
                Status::Dropped => continue,
                Status::Done => summary.done += 1,
                Status::Blocked => summary.blocked += 1,
                Status::Doing if summary.current.is_none() => {
                    summary.current = Some(CurrentItem {
                        id: item.id.clone(),
                        title: item.title.clone(),
                        doing: true,
                    });
                }
                Status::Todo if next.is_none() => {
                    next = Some(CurrentItem {
                        id: item.id.clone(),
                        title: item.title.clone(),
                        doing: false,
                    });
                }
                Status::Doing | Status::Todo => {}
            }
            summary.total += 1;
        }
        if summary.current.is_none() {
            summary.current = next;
        }
        summary
    }

    pub fn apply(&self, update: &PlanUpdate, checked: &Checked<'_>) -> Result<(Self, PlanChanges)> {
        ensure!(
            update.change_count() > 0,
            "plan_update changed nothing: name at least one change"
        );
        ensure!(
            update.change_count() <= MAX_CHANGES_PER_CALL,
            "one plan_update carries at most {MAX_CHANGES_PER_CALL} changes"
        );
        refuse_repeated_marks(update)?;
        let mut plan = self.clone();
        let mut changed = PlanChanges {
            count: update.change_count(),
            ..PlanChanges::default()
        };
        let now = checked.now_unix_ms;
        if let Some(title) = &update.title {
            plan.title = one_line(title, "the plan's title", MAX_TITLE_BYTES)?;
            changed.title = true;
            changed.messages.push("Titled the plan.".to_owned());
        }
        for section in &update.sections {
            let id = plan.add_section(section)?;
            changed.sections.insert(id.clone());
            let mut added = Vec::new();
            for item in &section.items {
                let item_id = plan.add_item(&id, item, checked)?;
                changed.items.insert(item_id.clone());
                added.push(item_id);
            }
            changed.messages.push(if added.is_empty() {
                format!("Added section {id}.")
            } else {
                format!("Added section {id} with {}.", added.join(", "))
            });
        }
        for item in &update.add {
            let section = normalize_name(&item.section);
            ensure!(
                plan.section_index(&section).is_some(),
                "there is no section {section}; add it in sections first"
            );
            let id = plan.add_item(&section, item, checked)?;
            changed.touch(&plan, &id);
            changed.messages.push(format!("Added {id}."));
        }
        for edit in &update.edit {
            changed.messages.push(plan.edit(edit, checked)?);
            changed.touch(&plan, &edit.id);
        }
        for movement in &update.moves {
            changed.touch(&plan, &movement.id);
            changed.messages.push(plan.relocate(movement)?);
            changed.touch(&plan, &movement.id);
        }
        for (marks, status, verb) in [
            (&update.reopen, Status::Todo, "Reopened"),
            (&update.start, Status::Doing, "Started"),
            (&update.block, Status::Blocked, "Blocked"),
            (&update.drop, Status::Dropped, "Dropped"),
            (&update.done, Status::Done, "Done:"),
        ] {
            let mut names = Vec::new();
            for mark in marks {
                let id = plan.mark(mark, status, checked)?;
                changed.touch(&plan, &id);
                names.push(id);
            }
            if !names.is_empty() {
                changed
                    .messages
                    .push(format!("{verb} {}.", names.join(", ")));
            }
        }
        ensure!(
            plan.sections.len() <= MAX_SECTIONS,
            "a plan holds at most {MAX_SECTIONS} sections"
        );
        ensure!(
            plan.item_count() <= MAX_ITEMS,
            "a plan holds at most {MAX_ITEMS} items"
        );
        plan.updated_unix_ms = now;
        plan.revision = self
            .revision
            .checked_add(1)
            .context("plan revision exhausted")?;
        plan.validate()?;
        Ok((plan, changed))
    }

    fn add_section(&mut self, section: &NewSection) -> Result<String> {
        ensure!(
            self.sections.len() < MAX_SECTIONS,
            "a plan holds at most {MAX_SECTIONS} sections"
        );
        let title = one_line(&section.title, "a section's title", MAX_TITLE_BYTES)?;
        let after = section
            .after
            .as_deref()
            .map(|after| self.existing_section(after))
            .transpose()?;
        let id = section_name(self.sections_named);
        self.sections_named = self
            .sections_named
            .checked_add(1)
            .context("this plan has handed out every section name")?;
        self.sections.push(Section {
            id: id.clone(),
            title,
            kind: section.kind,
            after,
            items: Vec::new(),
            items_named: 0,
        });
        Ok(id)
    }

    fn existing_section(&self, id: &str) -> Result<String> {
        let id = normalize_name(id);
        ensure!(
            self.section_index(&id).is_some(),
            "there is no section {id}"
        );
        Ok(id)
    }

    fn dependencies(&self, depends_on: &[String], own: Option<&str>) -> Result<Vec<String>> {
        ensure!(
            depends_on.len() <= MAX_DEPENDENCIES,
            "an item depends on at most {MAX_DEPENDENCIES} others"
        );
        let mut names = Vec::new();
        for dependency in depends_on {
            let dependency = normalize_name(dependency);
            ensure!(
                self.locate(&dependency).is_some(),
                "there is no item {dependency} to depend on"
            );
            ensure!(
                Some(dependency.as_str()) != own,
                "an item cannot depend on itself"
            );
            if !names.contains(&dependency) {
                names.push(dependency);
            }
        }
        Ok(names)
    }

    fn child(&self, child: &str, checked: &Checked<'_>) -> Result<String> {
        let child = child.trim().to_ascii_lowercase();
        ensure!(
            crate::is_chat_identity(&child) && (checked.is_own_child)(&child),
            "{child} is not a chat this chat started; bind an item only to a child of yours"
        );
        Ok(child)
    }

    fn position(&self, section: usize, place: &Place) -> Result<usize> {
        let items = &self.sections[section].items;
        Ok(match place {
            Place::End => items.len(),
            Place::After(id) | Place::Before(id) => {
                let id = normalize_name(id);
                let index = items
                    .iter()
                    .position(|item| item.id == id)
                    .with_context(|| {
                        format!(
                            "there is no item {id} in section {}",
                            self.sections[section].id
                        )
                    })?;
                if matches!(place, Place::After(_)) {
                    index + 1
                } else {
                    index
                }
            }
        })
    }

    fn add_item(&mut self, section: &str, item: &NewItem, checked: &Checked<'_>) -> Result<String> {
        ensure!(
            self.item_count() < MAX_ITEMS,
            "a plan holds at most {MAX_ITEMS} items"
        );
        ensure!(
            matches!(item.status, Status::Todo | Status::Doing | Status::Done),
            "a new item starts as todo, doing or done; block or drop it afterwards"
        );
        let title = one_line(&item.title, "an item's title", MAX_TITLE_BYTES)?;
        let detail = bounded(&item.detail, "an item's detail", MAX_DETAIL_BYTES)?;
        let depends_on = self.dependencies(&item.depends_on, None)?;
        let child = item
            .child
            .as_deref()
            .map(|child| self.child(child, checked))
            .transpose()?;
        let index = self
            .section_index(section)
            .with_context(|| format!("there is no section {section}"))?;
        let at = self.position(index, &item.place)?;
        let target = &mut self.sections[index];
        target.items_named = target
            .items_named
            .checked_add(1)
            .context("this section has handed out every item name")?;
        let id = format!("{}{}", target.id, target.items_named);
        let now = checked.now_unix_ms;
        target.items.insert(
            at,
            Item {
                id: id.clone(),
                title,
                detail,
                status: item.status,
                note: String::new(),
                commit: None,
                child,
                depends_on,
                added_unix_ms: now,
                changed_unix_ms: now,
                history: vec![Change {
                    at_unix_ms: now,
                    status: item.status,
                    note: String::new(),
                }],
            },
        );
        Ok(id)
    }

    fn edit(&mut self, edit: &Edit, checked: &Checked<'_>) -> Result<String> {
        let id = normalize_name(&edit.id);
        if let Some(index) = self.section_index(&id) {
            ensure!(
                edit.detail.is_none() && edit.depends_on.is_none() && edit.child.is_none(),
                "a section takes only a new title, kind or after; detail, depends_on and child belong to items"
            );
            let after = match &edit.after {
                None => None,
                Some(None) => Some(None),
                Some(Some(after)) => {
                    let after = self.existing_section(after)?;
                    ensure!(after != id, "a section cannot follow itself");
                    Some(Some(after))
                }
            };
            let section = &mut self.sections[index];
            if let Some(title) = &edit.title {
                section.title = one_line(title, "a section's title", MAX_TITLE_BYTES)?;
            }
            if let Some(kind) = edit.kind {
                section.kind = kind;
            }
            if let Some(after) = after {
                section.after = after;
            }
            return Ok(format!("Edited section {id}."));
        }
        let (section, index) = self
            .locate(&id)
            .with_context(|| format!("there is no item or section {id}"))?;
        ensure!(
            edit.kind.is_none() && edit.after.is_none(),
            "kind and after belong to sections, not to item {id}"
        );
        let depends_on = edit
            .depends_on
            .as_deref()
            .map(|depends_on| self.dependencies(depends_on, Some(&id)))
            .transpose()?;
        let child = match &edit.child {
            None => None,
            Some(None) => Some(None),
            Some(Some(child)) => Some(Some(self.child(child, checked)?)),
        };
        let item = &mut self.sections[section].items[index];
        if let Some(title) = &edit.title {
            item.title = one_line(title, "an item's title", MAX_TITLE_BYTES)?;
        }
        if let Some(detail) = &edit.detail {
            item.detail = bounded(detail, "an item's detail", MAX_DETAIL_BYTES)?;
        }
        if let Some(depends_on) = depends_on {
            item.depends_on = depends_on;
        }
        if let Some(child) = child {
            item.child = child;
        }
        Ok(format!("Edited {id}."))
    }

    fn relocate(&mut self, movement: &Move) -> Result<String> {
        let id = normalize_name(&movement.id);
        let (from, index) = self
            .locate(&id)
            .with_context(|| format!("there is no item {id} to move"))?;
        let to = match &movement.section {
            Some(section) => {
                let section = self.existing_section(section)?;
                self.section_index(&section)
                    .context("the section just found is gone")?
            }
            None => from,
        };
        if let Place::After(other) | Place::Before(other) = &movement.place {
            ensure!(
                normalize_name(other) != id,
                "an item cannot move next to itself"
            );
        }
        let item = self.sections[from].items.remove(index);
        let at = match self.position(to, &movement.place) {
            Ok(at) => at,
            Err(error) => {
                self.sections[from].items.insert(index, item);
                return Err(error);
            }
        };
        self.sections[to].items.insert(at, item);
        Ok(format!("Moved {id} into section {}.", self.sections[to].id))
    }

    fn mark(&mut self, mark: &Mark, status: Status, checked: &Checked<'_>) -> Result<String> {
        let id = normalize_name(&mark.id);
        let (section, index) = self
            .locate(&id)
            .with_context(|| format!("there is no item {id}"))?;
        let note = bounded(&mark.note, "a reason or evidence", MAX_NOTE_BYTES)?;
        if matches!(status, Status::Blocked | Status::Dropped) {
            ensure!(!note.is_empty(), "say why {id} is {}", status.key());
        }
        let commit = match &mark.commit {
            Some(commit) => {
                let commit = commit.trim().to_ascii_lowercase();
                ensure!(
                    is_commit(&commit),
                    "the commit for {id} must be a full commit id"
                );
                ensure!(
                    (checked.is_on_branch)(&commit),
                    "commit {commit} is not on this chat's branch; name a commit on it, or leave commit out"
                );
                Some(commit)
            }
            None => None,
        };
        let now = checked.now_unix_ms;
        let item = &mut self.sections[section].items[index];
        let changed_status = item.status != status;
        item.status = status;
        item.note = note.clone();
        if status == Status::Done {
            if commit.is_some() {
                item.commit = commit;
            }
        } else {
            item.commit = None;
        }
        if changed_status || !note.is_empty() {
            item.changed_unix_ms = now;
            item.history.push(Change {
                at_unix_ms: now,
                status,
                note,
            });
            let excess = item.history.len().saturating_sub(MAX_ITEM_HISTORY);
            item.history.drain(..excess);
        }
        Ok(id)
    }
}

fn refuse_repeated_marks(update: &PlanUpdate) -> Result<()> {
    let mut seen = BTreeSet::new();
    for mark in update
        .reopen
        .iter()
        .chain(&update.start)
        .chain(&update.block)
        .chain(&update.drop)
        .chain(&update.done)
    {
        let id = normalize_name(&mark.id);
        if !seen.insert(id.clone()) {
            bail!("{id} is named in more than one status change in this call");
        }
    }
    Ok(())
}
