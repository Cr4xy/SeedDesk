//! The Keyboard page's two shortcut tabs: the desktop's own actions, places
//! and commands, with what Super+Escape does among them, and the application
//! actions managed through SeedDesk's authenticated settings relay.
use crate::keyboard::{
    app::{App, Target},
    geom::Rect,
    inspect::Hit,
    paint::Brush,
    shutdown_shortcut::Choice,
    theme,
    widget::{Hierarchy, WidgetSource},
};
use crate::localization::{message_with_detail as message, text as t, Failure};
use seeddesk_app_drawing::widget_source;
use seeddesk_app_drawing::{canvas::Canvas, text::Align};
use seeddesk_app_storage::owned_work::{Completion, OwnedWorkSlot, WorkerReply};
use seeddesk_app_widgets::choice::{self, RadioStyle};
use seeddesk_app_widgets::scroll_view::{Extent, ScrollView};
use seeddesk_app_widgets::scrollbar::{Look as ScrollbarLook, Scrollbar};
use serde::Deserialize;
#[cfg(test)]
use std::sync::mpsc;
use std::{
    collections::VecDeque,
    sync::{mpsc::Receiver, Arc},
    time::{Duration, Instant},
};
const STATUS_INTERVAL: Duration = Duration::from_secs(1);

pub const DEFINITION: WidgetSource = widget_source!(Definition);
pub const ACTION: WidgetSource = widget_source!(Action);
pub const DRAW: WidgetSource = widget_source!(Draw);
pub const HIT: WidgetSource = widget_source!(HitTest);
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct Row {
    pub application: String,
    #[serde(default)]
    pub application_label: String,
    pub id: String,
    pub description: String,
    pub trigger: Option<String>,
    pub enabled: bool,
    pub revoked: bool,
    pub live: bool,
    pub problem: Option<String>,
    #[serde(default)]
    pub kind: String,
    /// Which group of the list the desktop files the row under, by a name
    /// that does not change with the language; older desktops say nothing.
    #[serde(default)]
    pub group: String,
    #[serde(default)]
    pub save_status: Option<String>,
    #[serde(default)]
    pub save_error: Option<String>,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub terminal: bool,
}
impl Row {
    fn label(&self) -> &str {
        if self.application_label.is_empty() {
            self.application
                .strip_prefix("desktop:")
                .unwrap_or(&self.application)
        } else {
            &self.application_label
        }
    }

    /// Exact reversible identity; labels, row order and registration state are
    /// presentation, not identity. Oversized keys remain explicitly unsupported.
    pub fn control_id(&self, operation: &str) -> Option<String> {
        if self.application.is_empty()
            || self.id.is_empty()
            || !matches!(
                operation,
                "row" | "status" | "change" | "enable" | "disable" | "forget" | "edit" | "remove"
            )
        {
            return None;
        }
        let length = "shortcut///".len()
            + self.application.len().checked_mul(2)?
            + self.id.len().checked_mul(2)?
            + operation.len();
        if length > seeddesk_app_ui::inventory::MAX_CONTROL_ID_BYTES {
            return None;
        }
        let hex = |value: &str| {
            const DIGITS: &[u8; 16] = b"0123456789abcdef";
            let mut encoded = String::with_capacity(value.len() * 2);
            for byte in value.bytes() {
                encoded.push(char::from(DIGITS[usize::from(byte >> 4)]));
                encoded.push(char::from(DIGITS[usize::from(byte & 15)]));
            }
            encoded
        };
        Some(format!(
            "shortcut/{}/{}/{operation}",
            hex(&self.application),
            hex(&self.id)
        ))
    }
}
type ForegroundStarter = Box<dyn Fn(Job) -> Receiver<Result<Reply, Failure>>>;

#[derive(Default)]
pub struct Page {
    pub open: bool,
    /// Another tab or page is shown instead: nothing is read again for a
    /// list nobody sees.
    hidden: bool,
    pub desktop: bool,
    pub rows: Vec<Row>,
    pub query: seeddesk_app_widgets::field::Field,
    pub filter: Filter,
    /// The chosen row, by its exact identity rather than its place, so a
    /// list read again keeps it chosen.
    pub selected: Option<(String, String)>,
    pub scroll: ScrollView,
    /// How far the groups beside the list are scrolled, in pixels.
    pub filter_scroll: ScrollView,
    /// A group was chosen without a press on it, and is still to be brought into view.
    pub filter_chosen: bool,
    pub reason: Option<Failure>,
    pub editor: Option<super::command_editor::Editor>,
    reason_from_status: bool,
    queued: VecDeque<Job>,
    active: Option<(Job, Arc<()>)>,
    starter: Option<ForegroundStarter>,
    status_work: OwnedWorkSlot<Result<Reply, Failure>>,
    revision: Arc<()>,
    observed_revision: Option<Arc<()>>,
    status_due: Option<Instant>,
}
#[derive(Clone, Debug)]
enum Job {
    Refresh {
        select_requested: bool,
        application: Option<String>,
    },
    Change {
        application: String,
        id: String,
        operation: String,
    },
    Command {
        operation: &'static str,
        id: String,
        name: String,
        command: String,
        terminal: bool,
    },
}
impl Job {
    fn same_control(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Refresh { .. }, Self::Refresh { .. }) => true,
            (
                Self::Change {
                    application: a,
                    id: i,
                    ..
                },
                Self::Change {
                    application: b,
                    id: j,
                    ..
                },
            ) => a == b && i == j,
            (Self::Command { .. }, Self::Command { .. }) => true,
            _ => false,
        }
    }
    fn run(self) -> Result<Reply, Failure> {
        match self {
            Self::Refresh { application, .. } => {
                request("query", application.as_deref().unwrap_or(""), "")
            }
            Self::Change {
                application,
                id,
                operation,
            } => request(&operation, &application, &id),
            Self::Command {
                operation,
                id,
                name,
                command,
                terminal,
            } => request_command(operation, &id, &name, &command, terminal),
        }
    }
}
fn start_foreground(job: Job) -> Receiver<Result<Reply, Failure>> {
    super::work::run_job(move || job.run())
}

#[derive(Debug, Deserialize)]
struct Reply {
    version: u32,
    rows: Vec<Row>,
    application: Option<String>,
    reason: Option<String>,
    next: Option<usize>,
    #[serde(default)]
    revision: Option<u64>,
}
fn request_page(
    operation: &str,
    application: &str,
    id: &str,
    offset: usize,
) -> Result<Reply, Failure> {
    send(
        operation,
        serde_json::json!({"service":"application_shortcuts","version":1,"operation":operation,"application":application,"id":id,"offset":offset}),
    )
}
fn request_command(
    operation: &str,
    id: &str,
    name: &str,
    command: &str,
    terminal: bool,
) -> Result<Reply, Failure> {
    send(
        operation,
        serde_json::json!({"service":"application_shortcuts","version":1,"operation":operation,
            "application":super::desktop_shortcuts::CATEGORY,"id":id,"offset":0,
            "name":name,"command":command,"terminal":terminal}),
    )
}
fn send(operation: &str, request: serde_json::Value) -> Result<Reply, Failure> {
    let relay = if answers_after_person(operation, &request) {
        super::service::relay_after_person
    } else {
        super::service::relay
    };
    let reply: Reply = super::service::call_json(
        &request,
        operation != "query",
        "SeedDesk could not be reached. Reopen Settings and try again.",
        "Restart SeedDesk to use application shortcuts with this Settings version.",
        "shortcut",
        relay,
    )?;
    if reply.version != 1 || reply.rows.len() > 16 {
        return Err(Failure::owned(
            "SeedDesk returned an unsupported shortcut list.",
            &[],
        ));
    }
    Ok(reply)
}
/// The desktop opens its shortcut dialog for a desktop row's Change and
/// answers with the row once Save or Cancel closes it, however long the
/// person takes.
fn answers_after_person(operation: &str, request: &serde_json::Value) -> bool {
    operation == "change" && request["application"] == super::desktop_shortcuts::CATEGORY
}
fn request(operation: &str, application: &str, id: &str) -> Result<Reply, Failure> {
    if operation != "query" {
        return request_page(operation, application, id, 0);
    }
    collect_pages(|offset| request_page(operation, application, id, offset))
}
fn collect_pages(mut fetch: impl FnMut(usize) -> Result<Reply, Failure>) -> Result<Reply, Failure> {
    let mut reply = fetch(0)?;
    let maximum = if reply
        .rows
        .first()
        .is_some_and(|r| r.application == super::desktop_shortcuts::CATEGORY)
    {
        8192
    } else {
        128
    };
    let revision = reply.revision;
    for _ in 0..maximum / 16 {
        let Some(next) = reply.next else {
            return Ok(reply);
        };
        if next != reply.rows.len() || next == 0 || next >= maximum {
            break;
        }
        let page = fetch(next)?;
        if page.rows.is_empty() || next + page.rows.len() > maximum || page.revision != revision {
            break;
        }
        reply.rows.extend(page.rows);
        reply.next = page.next;
    }
    Err(Failure::owned(
        "The shortcut list changed while it was being read. Refresh and try again.",
        &[],
    ))
}

impl Page {
    pub fn refresh(&mut self, select_requested: bool) {
        self.submit(Job::Refresh {
            select_requested,
            application: self
                .desktop
                .then(|| super::desktop_shortcuts::CATEGORY.into()),
        });
    }
    pub fn show_application(&mut self, application: &str) {
        if self.desktop {
            self.rows.clear();
            self.scroll = ScrollView::default();
        }
        self.desktop = false;
        self.submit(Job::Refresh {
            select_requested: false,
            application: Some(application.to_owned()),
        });
    }
    pub fn change(&mut self, index: usize, operation: usize) {
        if self.refreshing() {
            return;
        }
        let Some(row) = self.rows.get(index) else {
            return;
        };
        if row.kind == "fixed" {
            return;
        }
        let Some(operation) = super::desktop_shortcuts::operation_name(row, operation) else {
            return;
        };
        match operation {
            "edit" => self.editor = Some(super::command_editor::Editor::for_row(row)),
            "remove-command" => {
                let id = row.id.clone();
                self.submit(Job::Command {
                    operation,
                    id,
                    name: String::new(),
                    command: String::new(),
                    terminal: false,
                });
            }
            _ => self.submit(Job::Change {
                application: row.application.clone(),
                id: row.id.clone(),
                operation: operation.into(),
            }),
        }
    }
    pub fn add_command(&mut self) {
        if self.desktop && self.editor.is_none() {
            self.editor = Some(super::command_editor::Editor::new());
        }
    }
    pub fn save_command(&mut self) {
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        if editor.pending {
            return;
        }
        editor.pending = true;
        editor.complaint = None;
        let job = Job::Command {
            operation: editor.operation(),
            id: editor.id.clone().unwrap_or_default(),
            name: editor.name.text().to_owned(),
            command: editor.command.text().to_owned(),
            terminal: editor.terminal,
        };
        self.submit(job);
    }
    /// Put the question away without saving what it says. A request already
    /// on its way still finishes, and the list then shows what it did.
    pub fn cancel_command(&mut self) {
        self.editor = None;
    }
    fn submit(&mut self, job: Job) {
        self.revision = Arc::new(());
        self.reason_from_status = false;
        self.queued.retain(|old| !old.same_control(&job));
        self.queued.push_back(job);
        self.start_next();
        self.drain_foreground();
    }
    fn start_next(&mut self) {
        if self.status_work.is_busy() {
            return;
        }
        if let Some(job) = self.queued.pop_front() {
            self.active = Some((job.clone(), self.revision.clone()));
            self.status_work
                .start_foreground(|| {
                    self.starter
                        .as_ref()
                        .map_or_else(|| start_foreground(job.clone()), |start| start(job.clone()))
                })
                .expect("idle shortcut domain");
        }
    }
    pub fn refreshing(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|(job, _)| matches!(job, Job::Refresh { .. }))
            || self
                .queued
                .iter()
                .any(|job| matches!(job, Job::Refresh { .. }))
    }
    pub fn work(&self) -> Option<&seeddesk_app_ui::inventory::WorkSnapshot> {
        self.status_work.foreground_work()
    }
    fn drain_foreground(&mut self) -> bool {
        let mut changed = false;
        while self.active.is_some() {
            let Some(received) = self.status_work.try_receive() else {
                break;
            };
            let (job, revision) = self.active.take().expect("foreground request");
            let current = Arc::ptr_eq(&revision, &self.revision);
            let superseded = self.queued.iter().any(|new| new.same_control(&job));
            let completion = match received.reply {
                WorkerReply::Answer(Ok(reply)) => {
                    let refused = reply.reason.is_some();
                    let asked = matches!(job, Job::Command { .. }) && self.editor.is_some();
                    if asked {
                        let editor = self.editor.as_mut().expect("open command question");
                        editor.pending = false;
                        editor.complaint = reply.reason.clone();
                    } else if current || refused {
                        self.reason = reply.reason.clone().map(Failure::External);
                    }
                    match job {
                        Job::Refresh {
                            select_requested,
                            application,
                        } if current => {
                            self.rows = reply.rows;
                            self.rows.sort_by(|a, b| {
                                (&a.application, &a.id).cmp(&(&b.application, &b.id))
                            });
                            let application = application.or(if select_requested {
                                reply.application
                            } else {
                                None
                            });
                            // App-tab refreshes scoped to one application select its first action;
                            // the desktop tab always requests and displays its full category list.
                            if let Some((at, application)) = application
                                .filter(|_| !self.desktop)
                                .and_then(|application| {
                                    self.rows
                                        .iter()
                                        .position(|r| r.application == application)
                                        .map(|at| (at, application))
                                })
                            {
                                self.open = true;
                                self.filter = Filter::Group(application);
                                self.filter_chosen = true;
                                self.select(Some(at));
                                self.scroll = ScrollView::default();
                            }
                        }
                        Job::Change {
                            application, id, ..
                        } if !superseded => {
                            if let Some(row) = self
                                .rows
                                .iter_mut()
                                .find(|r| r.application == application && r.id == id)
                            {
                                if let Some(new) = reply
                                    .rows
                                    .into_iter()
                                    .find(|r| r.application == application && r.id == id)
                                {
                                    *row = new;
                                }
                            }
                        }
                        Job::Command { operation, .. } if !refused => {
                            if operation != "remove-command" {
                                self.editor = None;
                            }
                            // A command added, renamed or removed changes the
                            // list itself, so it is read again whole.
                            self.queued.push_back(Job::Refresh {
                                select_requested: false,
                                application: Some(super::desktop_shortcuts::CATEGORY.into()),
                            });
                        }
                        _ => {}
                    }
                    if refused {
                        Completion::Failed
                    } else {
                        Completion::Succeeded
                    }
                }
                failure => {
                    let reason = match failure {
                        WorkerReply::Answer(Err(reason)) => reason,
                        _ => super::service::transport_failure(
                            "uncertain: shortcut worker ended without an answer".into(),
                            "SeedDesk could not be reached. Reopen Settings and try again.",
                            matches!(job, Job::Change { .. } | Job::Command { .. }),
                        ),
                    };
                    match self.editor.as_mut() {
                        Some(editor) if matches!(job, Job::Command { .. }) => {
                            editor.pending = false;
                            editor.complaint = Some(reason.render());
                        }
                        _ => self.reason = Some(reason),
                    }
                    Completion::Failed
                }
            };
            self.status_work
                .accept(&received.token, completion)
                .expect("owned shortcut reply");
            self.status_due = Some(Instant::now() + STATUS_INTERVAL);
            self.start_next();
            changed = true;
        }
        changed
    }
    /// Update only text/status for existing rows. Controls retain their exact
    /// identities and meanings; new registrations appear on explicit Refresh.
    pub fn poll_status(&mut self, now: Instant) -> bool {
        let category = if self.desktop {
            super::desktop_shortcuts::CATEGORY
        } else {
            ""
        };
        self.poll_status_with(now, || {
            super::work::observe_job(move || request("query", category, ""))
        })
    }

    fn poll_status_with(
        &mut self,
        now: Instant,
        start: impl FnOnce() -> Receiver<Result<Reply, Failure>>,
    ) -> bool {
        let mut changed = self.drain_foreground();
        if self.active.is_none() {
            if let Some(received) = self.status_work.try_receive() {
                let current = self
                    .observed_revision
                    .take()
                    .is_some_and(|revision| Arc::ptr_eq(&revision, &self.revision));
                let completion = match received.reply {
                    WorkerReply::Answer(Ok(reply)) if current => {
                        if self.reason_from_status {
                            self.reason = reply.reason.clone().map(Failure::External);
                            self.reason_from_status = self.reason.is_some();
                        }
                        self.take_status(reply);
                        Completion::Succeeded
                    }
                    WorkerReply::Answer(Err(reason)) if current => {
                        self.reason = Some(Failure::context("shortcut-status-failed", reason));
                        self.reason_from_status = true;
                        Completion::Failed
                    }
                    _ => Completion::Failed,
                };
                self.status_work
                    .accept(&received.token, completion)
                    .expect("owned status reply");
                self.status_due = Some(now + STATUS_INTERVAL);
                changed = true;
            }
        }
        self.start_next();
        // An application's registration changes on its own, so its tab
        // reads again every so often. Desktop rows change only when somebody
        // saves, and then only until the save's receipt is in.
        if self.watches_status() && !self.status_work.is_busy() {
            let due = *self.status_due.get_or_insert(now + STATUS_INTERVAL);
            if now >= due {
                self.observed_revision = Some(self.revision.clone());
                self.status_work
                    .start_observation(start)
                    .expect("idle status query");
                changed = true;
            }
        }
        changed
    }

    pub fn status_wait(&self, now: Instant) -> Option<Duration> {
        if !self.watches_status() || self.status_work.is_busy() {
            return None;
        }
        Some(
            self.status_due
                .map_or(STATUS_INTERVAL, |due| due.saturating_duration_since(now)),
        )
    }

    /// The tab is shown or put behind another. Shown again, its list is
    /// read at once; what changed meanwhile went unseen.
    pub fn shown(&mut self, shown: bool, now: Instant) {
        if shown && self.hidden {
            self.status_due = Some(now);
        }
        self.hidden = !shown;
    }

    fn watches_status(&self) -> bool {
        self.open
            && !self.hidden
            && (!self.desktop
                || self
                    .rows
                    .iter()
                    .any(|row| row.save_status.as_deref() == Some("saving")))
    }

    /// Only existing identities are updated. Automatic status never discovers
    /// or reorders controls, or replaces a newer foreground choice.
    fn take_status(&mut self, reply: Reply) -> bool {
        let mut changed = false;
        for row in &mut self.rows {
            if let Some(new) = reply
                .rows
                .iter()
                .find(|n| n.application == row.application && n.id == row.id)
            {
                if row != new {
                    *row = new.clone();
                    changed = true;
                }
            }
        }
        changed
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Filter {
    #[default]
    All,
    /// Only actions a key reaches now, fixed keys included: the overview of
    /// what every bound key does.
    Assigned,
    Group(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    Heading { label: String, count: usize },
    Entry(usize),
}

fn group_of(row: &Row, desktop: bool) -> (u8, String, String) {
    if !desktop {
        return (0, row.application.clone(), row.label().to_owned());
    }
    let fixed = (10, "fixed".to_owned(), t("Fixed keys").to_owned());
    let named =
        |order, key: &str, label: &'static str| (order, key.to_owned(), t(label).to_owned());
    match (row.group.as_str(), row.kind.as_str()) {
        ("commands", _) | (_, "command") => named(0, "commands", "My commands"),
        ("window", _) => named(1, "window", "Window"),
        ("desktops", _) => named(2, "desktops", "Desktops"),
        ("capture", _) => named(3, "capture", "Capture"),
        ("session", _) => named(4, "session", "Session"),
        ("desktop-settings", _) => named(5, "desktop-settings", "Desktop settings"),
        ("places", _) => (
            6,
            format!("places/{}", row.application_label),
            row.application_label.clone(),
        ),
        ("programs", _) | (_, "launch") => named(8, "programs", "Programs"),
        ("bar", _) => named(9, "bar", "Bar"),
        (_, "fixed") => fixed,
        _ => named(7, "other", "Other actions"),
    }
}

pub fn assigned(row: &Row) -> bool {
    row.trigger.is_some() && (row.enabled || row.kind == "fixed")
}

pub fn name_of(row: &Row) -> &str {
    if row.kind == "fixed" && row.id == SHUTDOWN_KEY {
        t("Super+Escape shutdown key")
    } else {
        &row.description
    }
}

const SHUTDOWN_KEY: &str = "shutdown";

fn is_shutdown_key(row: &Row) -> bool {
    row.kind == "fixed" && row.id == SHUTDOWN_KEY
}

impl Page {
    pub fn selected_index(&self) -> Option<usize> {
        let (application, id) = self.selected.as_ref()?;
        self.rows
            .iter()
            .position(|row| &row.application == application && &row.id == id)
    }
    pub fn select(&mut self, index: Option<usize>) {
        self.selected = index
            .and_then(|index| self.rows.get(index))
            .map(|row| (row.application.clone(), row.id.clone()));
    }
    fn answers(&self, row: &Row, query: &seeddesk_app_ui::search::Query) -> bool {
        query.is_empty()
            || query.matches_any([
                name_of(row),
                row.description.as_str(),
                row.label(),
                row.trigger.as_deref().unwrap_or(""),
                row.command.as_str(),
            ])
    }
    pub fn items(&self) -> Vec<Item> {
        let query = seeddesk_app_ui::search::Query::new(self.query.text());
        let mut shown = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| self.answers(row, &query))
            .map(|(index, row)| (group_of(row, self.desktop), index))
            .filter(|((_, key, _), index)| match &self.filter {
                Filter::All => true,
                Filter::Assigned => assigned(&self.rows[*index]),
                Filter::Group(group) => group == key,
            })
            .collect::<Vec<_>>();
        shown.sort_by(|((order, key, _), a), ((other_order, other_key, _), b)| {
            (order, key).cmp(&(other_order, other_key)).then_with(|| {
                // Within the session's group the shutdown key stands
                // right after the Shut down action it answers beside.
                let rank = |index: &usize| u8::from(is_shutdown_key(&self.rows[*index]));
                let fold =
                    |index: &usize| seeddesk_app_ui::search::fold(name_of(&self.rows[*index]));
                (fold(a), rank(a)).cmp(&(fold(b), rank(b)))
            })
        });
        let mut items = Vec::new();
        let mut at = 0;
        while at < shown.len() {
            let key = &shown[at].0 .1;
            let end = shown[at..]
                .iter()
                .position(|(group, _)| &group.1 != key)
                .map_or(shown.len(), |offset| at + offset);
            items.push(Item::Heading {
                label: shown[at].0 .2.clone(),
                count: end - at,
            });
            items.extend(shown[at..end].iter().map(|(_, index)| Item::Entry(*index)));
            at = end;
        }
        items
    }
    pub fn filters(&self) -> Vec<(Filter, String, usize)> {
        let mut groups: Vec<(u8, String, String, usize)> = Vec::new();
        for row in &self.rows {
            let (order, key, label) = group_of(row, self.desktop);
            match groups.iter_mut().find(|group| group.1 == key) {
                Some(group) => group.3 += 1,
                None => groups.push((order, key, label, 1)),
            }
        }
        groups.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
        let mut filters = vec![
            (Filter::All, t("Everything").to_owned(), self.rows.len()),
            (
                Filter::Assigned,
                t("Assigned keys").to_owned(),
                self.rows.iter().filter(|row| assigned(row)).count(),
            ),
        ];
        filters.extend(
            groups
                .into_iter()
                .map(|(_, key, label, count)| (Filter::Group(key), label, count)),
        );
        filters
    }
    pub fn choose_filter(&mut self, index: usize) {
        if let Some((filter, _, _)) = self.filters().into_iter().nth(index) {
            self.filter = filter;
            self.scroll = ScrollView::default();
        }
    }
    pub fn step_selection(&mut self, steps: isize) -> bool {
        let entries = self
            .items()
            .into_iter()
            .filter_map(|item| match item {
                Item::Entry(index) => Some(index),
                Item::Heading { .. } => None,
            })
            .collect::<Vec<_>>();
        if entries.is_empty() {
            return false;
        }
        let at = self
            .selected_index()
            .and_then(|selected| entries.iter().position(|index| *index == selected));
        let next = match at {
            None if steps < 0 => entries.len() - 1,
            None => 0,
            Some(at) => (at as isize + steps).clamp(0, entries.len() as isize - 1) as usize,
        };
        let changed = at != Some(next);
        self.select(Some(entries[next]));
        changed
    }
}

/// Every box on this page carries words, so its logical pixels grow with the
/// chosen text size.
fn scaled(pixels: i32) -> i32 {
    seeddesk_ui::appearance::metric(pixels)
}
fn margin() -> i32 {
    scaled(16)
}
fn heading_height() -> i32 {
    scaled(30)
}
fn row_height() -> i32 {
    scaled(36)
}
fn filter_height() -> i32 {
    scaled(30)
}
/// One line of what is said about the chosen row.
fn detail_line() -> i32 {
    scaled(20)
}
/// How many lines are kept for what is said about the chosen row, whichever
/// row that is: three, or fewer in a window so low that the list would lose
/// its rows to them.
fn detail_lines(column: Rect) -> i32 {
    let spare = column.height - scaled(112) - scaled(12) - 5 * row_height();
    1 + (spare / detail_line()).clamp(0, 2)
}
fn detail_height(column: Rect) -> i32 {
    scaled(112) + (detail_lines(column) - 1) * detail_line()
}
fn key_height() -> i32 {
    scaled(24)
}
fn item_height(item: &Item) -> i32 {
    match item {
        Item::Heading { .. } => heading_height(),
        Item::Entry(_) => row_height(),
    }
}

#[derive(Clone, Debug)]
pub struct Control {
    pub target: Target,
    pub rectangle: Rect,
    pub visible: Rect,
    pub label: String,
}

#[derive(Clone, Debug)]
pub struct SuperEscape {
    pub group: Rect,
    pub answers: Vec<Answer>,
}
#[derive(Clone, Copy, Debug)]
pub struct Answer {
    pub row: Rect,
    pub ring: Rect,
    pub label: Rect,
}

#[derive(Clone, Debug)]
pub struct Layout {
    pub search: Rect,
    pub search_text: Rect,
    pub viewport: Rect,
    pub bar: Scrollbar,
    pub filters: Rect,
    pub filter_bar: Scrollbar,
    pub filter_extent: Extent,
    pub items: Vec<(Item, Rect)>,
    pub detail: Rect,
    pub detail_name: Rect,
    pub detail_text: Rect,
    pub detail_keys: Rect,
    pub controls: Vec<Control>,
    pub super_escape: Option<SuperEscape>,
}

fn list_column(app: &App) -> (Rect, Rect) {
    let top = margin() + theme::button_height() + scaled(12);
    let height = (app.height - top - margin()).max(1);
    let filters = (app.width / 4).clamp(scaled(150), scaled(240));
    let rail = Rect::new(margin(), top, filters, height);
    let x = rail.right() + scaled(16);
    let column = Rect::new(x, top, (app.width - margin() - x).max(1), height);
    (rail, column)
}

pub fn viewport(app: &App) -> Rect {
    let (_, column) = list_column(app);
    Rect::new(
        column.x,
        column.y,
        (column.width - scaled(14)).max(1),
        (column.height - detail_height(column) - scaled(12)).max(1),
    )
}

pub fn extent(app: &App) -> Extent {
    let content: i32 = app.shortcuts.items().iter().map(item_height).sum();
    Extent::pixels(content.saturating_add(scaled(8)), viewport(app).height)
}

pub fn item_top(app: &App, wanted: usize) -> Option<(i32, i32)> {
    let mut top = 0;
    for item in app.shortcuts.items() {
        let height = item_height(&item);
        if item == Item::Entry(wanted) {
            return Some((top, height));
        }
        top += height;
    }
    None
}

/// Where the chosen group starts among the groups, and how tall it is.
pub fn filter_top(app: &App) -> Option<(usize, usize)> {
    let height = usize::try_from(filter_height()).ok()?;
    let at = (app.shortcuts.filters().iter())
        .position(|(filter, _, _)| *filter == app.shortcuts.filter)?;
    Some((at * height, height))
}

fn tool(app: &App) -> (Target, &'static str) {
    if app.shortcuts.desktop {
        (Target::AddCommand, t("Add command…"))
    } else {
        (Target::ShortcutRefresh, t("Refresh"))
    }
}

fn offered(row: &Row) -> Vec<(usize, &'static str)> {
    if row.kind == "fixed" {
        return Vec::new();
    }
    super::desktop_shortcuts::operations(row)
        .into_iter()
        .enumerate()
        .filter(
            |(operation, _)| match super::desktop_shortcuts::operation_name(row, *operation) {
                Some("enable") => !row.enabled,
                Some("disable") => row.enabled,
                _ => true,
            },
        )
        .collect()
}

pub fn layout(app: &App) -> Layout {
    let (rail, column) = list_column(app);
    let viewport = viewport(app);
    let extent = extent(app);
    let mut controls = Vec::new();
    let mut add = |target, rectangle: Rect, label: String, clip: Option<Rect>| {
        let visible = clip.map_or(rectangle, |clip| rectangle.intersect(clip));
        if !visible.is_empty() {
            controls.push(Control {
                target,
                rectangle,
                visible,
                label,
            });
        }
    };

    let (target, label) = tool(app);
    let tool_width = app.text.measure(label, theme::small_size()) + scaled(32);
    let tool_box = Rect::new(
        app.width - margin() - tool_width,
        margin(),
        tool_width,
        theme::button_height(),
    );
    add(target, tool_box, label.to_owned(), None);
    let search = Rect::new(
        margin(),
        margin(),
        (tool_box.x - scaled(16) - margin()).clamp(1, scaled(520)),
        theme::button_height(),
    );
    let search_text = search.inset_xy(theme::FIELD_PADDING, 0);

    let filters = app.shortcuts.filters();
    let filter_extent = Extent::pixels(filters.len() as i32 * filter_height(), rail.height);
    let filter_offset =
        i32::try_from(app.shortcuts.filter_scroll.within(filter_extent)).unwrap_or(i32::MAX);
    for (index, (_, label, _)) in filters.into_iter().enumerate() {
        let rectangle = Rect::new(
            rail.x,
            rail.y + index as i32 * filter_height() - filter_offset,
            rail.width,
            filter_height(),
        );
        add(Target::ShortcutFilter(index), rectangle, label, Some(rail));
    }

    let offset = i32::try_from(app.shortcuts.scroll.within(extent)).unwrap_or(i32::MAX);
    let mut y = viewport.y - offset;
    let mut items = Vec::new();
    for item in app.shortcuts.items() {
        let height = item_height(&item);
        let rectangle = Rect::new(viewport.x, y, viewport.width, height);
        y += height;
        if rectangle.intersect(viewport).is_empty() {
            continue;
        }
        items.push((item, rectangle));
    }

    let detail = Rect::new(
        column.x,
        viewport.bottom() + scaled(12),
        column.width,
        detail_height(column),
    );
    let inner = detail.inset_xy(scaled(14), scaled(10));
    let line = scaled(24);
    let detail_name = Rect::new(inner.x, inner.y, inner.width, line);
    let detail_text = Rect::new(
        inner.x,
        inner.y + line + scaled(2),
        inner.width,
        detail_lines(column) * detail_line(),
    );
    let detail_keys = detail_name;
    let actions_y = inner.bottom() - theme::button_height();
    let mut super_escape = None;
    if let Some(row) = app
        .shortcuts
        .selected_index()
        .and_then(|index| app.shortcuts.rows.get(index).map(|row| (index, row)))
        .filter(|_| app.shortcuts.editor.is_none())
    {
        let (index, row) = row;
        if is_shutdown_key(row) {
            let style = RadioStyle::standard();
            let width = inner.width / Choice::ALL.len() as i32;
            let answers = (0..Choice::ALL.len() as i32)
                .map(|at| {
                    let row = Rect::new(
                        inner.x + at * width,
                        actions_y,
                        width - scaled(8),
                        theme::button_height(),
                    );
                    let ring = choice::ring_in(row, &style);
                    let words = ring.right() + style.gap;
                    Answer {
                        row,
                        ring,
                        label: Rect::new(words, row.y, (row.right() - words).max(0), row.height),
                    }
                })
                .collect::<Vec<_>>();
            for (at, (answer, offered)) in answers.iter().zip(Choice::ALL).enumerate() {
                add(
                    Target::SuperEscape(at),
                    answer.row,
                    offered.label().to_owned(),
                    None,
                );
            }
            super_escape = Some(SuperEscape {
                group: Rect::new(inner.x, actions_y, inner.width, theme::button_height()),
                answers,
            });
        } else {
            let mut x = inner.x;
            for (operation, label) in offered(row) {
                let width = app.text.measure(label, theme::small_size()) + scaled(32);
                add(
                    Target::ShortcutAction(index, operation),
                    Rect::new(x, actions_y, width, theme::button_height()),
                    label.to_owned(),
                    Some(inner),
                );
                x += width + scaled(8);
            }
        }
    }

    let track = Rect::new(
        viewport.right() + scaled(4),
        viewport.y,
        scaled(10),
        viewport.height,
    );
    Layout {
        search,
        search_text,
        viewport,
        bar: app.shortcuts.scroll.bar(track, extent),
        filters: rail,
        // In the gap between the groups and the list, which is always kept free.
        filter_bar: app.shortcuts.filter_scroll.bar(
            Rect::new(rail.right() + scaled(3), rail.y, scaled(10), rail.height),
            filter_extent,
        ),
        filter_extent,
        items,
        detail,
        detail_name,
        detail_text,
        detail_keys,
        controls,
        super_escape,
    }
}

pub fn target(app: &App, x: f64, y: f64) -> Option<Target> {
    let layout = layout(app);
    if layout.bar.press(x, y).is_some() {
        return Some(Target::ShortcutScrollbar);
    }
    if layout.filter_bar.press(x, y).is_some() {
        return Some(Target::FilterScrollbar);
    }
    if layout.search.holds(x, y) {
        return Some(Target::ShortcutSearch);
    }
    if let Some(control) = layout.controls.iter().find(|c| c.visible.holds(x, y)) {
        return Some(control.target);
    }
    if !layout.viewport.holds(x, y) {
        return None;
    }
    layout
        .items
        .iter()
        .find_map(|(item, rectangle)| match item {
            Item::Entry(index) if rectangle.holds(x, y) => Some(Target::ShortcutRow(*index)),
            _ => None,
        })
}

/// The keys of a trigger the desktop wrote as `Ctrl+Shift+K (key position)`:
/// each key on its own cap, and the note after them.
pub fn keys(trigger: &str) -> (Vec<String>, Option<String>) {
    let (combination, note) = match trigger.rfind(" (") {
        Some(at) if trigger.ends_with(')') => (
            &trigger[..at],
            Some(trigger[at + 2..trigger.len() - 1].to_owned()),
        ),
        _ => (trigger, None),
    };
    let mut keys = Vec::new();
    let mut rest = combination;
    while !rest.is_empty() {
        // A plus that is the key itself stands at the start of what is left
        // or right after another plus.
        let end = rest[1..].find('+').map_or(rest.len(), |at| at + 1);
        keys.push(rest[..end].to_owned());
        rest = rest[end..].strip_prefix('+').unwrap_or(&rest[end..]);
    }
    (keys, note)
}

fn key_style() -> seeddesk_app_widgets::chip::ChipStyle {
    seeddesk_app_widgets::chip::ChipStyle {
        radius: Some(scaled(4)),
        ..seeddesk_app_widgets::chip::ChipStyle::standard()
    }
}

/// The caps for `trigger`, standing against the right edge of `area` and
/// centred in its height. Answers the left edge of what was drawn.
fn draw_keys(canvas: &mut Canvas, app: &App, area: Rect, trigger: &str) -> i32 {
    use seeddesk_app_widgets::chip;
    let style = key_style();
    let (caps, _) = keys(trigger);
    let gap = scaled(4);
    let widths = caps
        .iter()
        .map(|cap| chip::width(&app.text, &chip::Chip::new(cap), &style))
        .collect::<Vec<_>>();
    let total = widths.iter().sum::<i32>() + gap * (widths.len() as i32 - 1).max(0);
    let mut x = area.right() - total;
    let y = area.y + (area.height - key_height()) / 2;
    for (cap, width) in caps.iter().zip(widths) {
        chip::chip(
            canvas,
            &app.text,
            Rect::new(x, y, width, key_height()),
            &chip::Chip::new(cap),
            seeddesk_ui::ButtonState::Idle,
            seeddesk_ui::ButtonState::Idle,
            &style,
        );
        x += width + gap;
    }
    area.right() - total
}

fn remark(row: &Row, desktop: bool) -> (String, bool) {
    if let Some(problem) = row.problem.as_deref().or(row.save_error.as_deref()) {
        return (problem.to_owned(), true);
    }
    if row.kind != "fixed" && row.trigger.is_some() && !row.enabled {
        return (t("Switched off").to_owned(), false);
    }
    if row.kind == "command" {
        return (row.command.clone(), false);
    }
    if !desktop {
        return (super::desktop_shortcuts::status(row).to_owned(), false);
    }
    (String::new(), false)
}

fn control(b: &mut Brush<'_, '_>, app: &App, c: &Control) {
    let look = if matches!(c.target, Target::AddCommand) {
        seeddesk_app_widgets::controls::Look::Primary
    } else {
        seeddesk_app_widgets::controls::Look::Plain
    };
    b.button(
        c.rectangle,
        &c.label,
        look,
        theme::small_size(),
        app.button_state(c.target, true),
    );
}

pub fn draw(canvas: &mut Canvas, app: &App) {
    let layout = layout(app);
    let mut b = Brush::new(canvas, &app.text);
    b.field(
        layout.search,
        layout.search_text,
        &app.shortcuts.query,
        app.searching && app.shortcuts.editor.is_none(),
        if app.shortcuts.desktop {
            t("Search actions, places, commands and keys")
        } else {
            t("Search applications, actions and keys")
        },
    );
    for c in &layout.controls {
        if !matches!(
            c.target,
            Target::ShortcutFilter(_) | Target::SuperEscape(_) | Target::ShortcutAction(_, _)
        ) {
            control(&mut b, app, c);
        }
    }
    b.clipped(layout.filters, |b| draw_filters(b, app, &layout));
    layout.filter_bar.paint(b.canvas, ScrollbarLook::STANDARD);
    b.clipped(layout.viewport, |b| draw_items(b, app, &layout));
    layout.bar.paint(b.canvas, ScrollbarLook::STANDARD);
    draw_detail(&mut b, app, &layout);
}

fn draw_filters(b: &mut Brush<'_, '_>, app: &App, layout: &Layout) {
    let filters = app.shortcuts.filters();
    for c in layout
        .controls
        .iter()
        .filter(|c| matches!(c.target, Target::ShortcutFilter(_)))
    {
        let Target::ShortcutFilter(index) = c.target else {
            continue;
        };
        let Some((filter, label, count)) = filters.get(index) else {
            continue;
        };
        let _control = b.canvas.control_area(c.visible);
        let chosen = *filter == app.shortcuts.filter;
        let state = app.button_state(c.target, true);
        if chosen {
            b.canvas.fill(c.rectangle, theme::row_selected());
        } else if state == seeddesk_ui::ButtonState::Hovered {
            b.canvas.fill(c.rectangle, theme::role_row_hovered());
        }
        let inner = c.rectangle.inset_xy(scaled(10), 0);
        let count = count.to_string();
        let count_width = b.text.measure(&count, theme::small_size()) + scaled(6);
        let (words, number) = inner.split_right(count_width.min(inner.width));
        let colour = if chosen {
            crate::theme::role_text_strong()
        } else {
            theme::role_text()
        };
        b.draw(words, Align::Left, label, theme::small_size(), colour);
        b.small(number, Align::Right, &count, theme::role_text_muted());
    }
}

fn draw_items(b: &mut Brush<'_, '_>, app: &App, layout: &Layout) {
    if layout.items.is_empty() {
        let said = if app.shortcuts.refreshing() && app.shortcuts.rows.is_empty() {
            if app.shortcuts.desktop {
                t("Reading desktop shortcuts…")
            } else {
                t("Reading application shortcuts…")
            }
        } else if !app.shortcuts.query.is_empty() {
            t("Nothing here answers that search.")
        } else if app.shortcuts.desktop {
            t("No action is under this heading.")
        } else {
            t("No application actions approved yet. Compatible applications ask SeedDesk for permission when registering shortcuts.")
        };
        for (index, line) in seeddesk_app_drawing::text::wrap(
            b.text,
            said,
            layout.viewport.width,
            theme::small_size(),
        )
        .iter()
        .take(3)
        .enumerate()
        {
            b.muted(
                Rect::new(
                    layout.viewport.x,
                    layout.viewport.y + scaled(8) + index as i32 * scaled(20),
                    layout.viewport.width,
                    scaled(20),
                ),
                line,
            );
        }
        return;
    }
    let selected = app.shortcuts.selected_index();
    for (item, rectangle) in &layout.items {
        match item {
            Item::Heading { label, count } => {
                b.muted(
                    Rect::new(
                        rectangle.x + scaled(4),
                        rectangle.bottom() - scaled(22),
                        rectangle.width - scaled(8),
                        scaled(20),
                    ),
                    &format!("{label}  ·  {count}"),
                );
                b.canvas.fill(
                    Rect::new(rectangle.x, rectangle.bottom() - 1, rectangle.width, 1),
                    theme::role_divider(),
                );
            }
            Item::Entry(index) => {
                let row = &app.shortcuts.rows[*index];
                let _control = b.canvas.control_area(rectangle.intersect(layout.viewport));
                if selected == Some(*index) {
                    b.canvas.fill(*rectangle, theme::row_selected());
                } else if app.hover == Some(Target::ShortcutRow(*index)) {
                    b.canvas.fill(*rectangle, theme::role_row_hovered());
                }
                let inner = rectangle.inset_xy(scaled(10), 0);
                let keys_left = match row.trigger.as_deref() {
                    Some(trigger) => draw_keys(b.canvas, app, inner, trigger),
                    None => {
                        b.small(inner, Align::Right, t("No key"), theme::role_text_muted());
                        inner.right() - b.text.measure(t("No key"), theme::small_size())
                    }
                };
                let room = (keys_left - inner.x - scaled(16)).max(0);
                let name_width = (room * 3 / 5).max(room.min(scaled(180)));
                let name = b.text.draw_in(
                    b.canvas,
                    Rect::new(inner.x, inner.y, name_width, inner.height),
                    Align::Left,
                    name_of(row),
                    theme::text_size(),
                    if row.kind == "fixed" || (!row.enabled && row.trigger.is_some()) {
                        theme::role_text_muted()
                    } else {
                        theme::role_text()
                    },
                );
                let (said, trouble) = remark(row, app.shortcuts.desktop);
                let x = inner.x + name.width + scaled(16);
                let width = (keys_left - scaled(16) - x).max(0);
                if !said.is_empty() && width > scaled(40) {
                    b.draw(
                        Rect::new(x, inner.y, width, inner.height),
                        Align::Left,
                        &said,
                        theme::small_size(),
                        if trouble {
                            crate::theme::role_text_error()
                        } else {
                            theme::role_text_muted()
                        },
                    );
                }
            }
        }
    }
}

fn draw_detail(b: &mut Brush<'_, '_>, app: &App, layout: &Layout) {
    b.canvas.fill(layout.detail, theme::role_panel());
    b.canvas.fill(
        Rect::new(layout.detail.x, layout.detail.y, layout.detail.width, 1),
        theme::role_divider(),
    );
    let failure = app
        .super_escape
        .reason
        .as_ref()
        .map(Failure::render)
        .or_else(|| app.shortcuts.reason.as_ref().map(Failure::render));
    let selected = app
        .shortcuts
        .selected_index()
        .and_then(|index| app.shortcuts.rows.get(index));
    let Some(row) = selected else {
        b.text(
            layout.detail_name,
            t("Choose an action to see its keys or change them."),
            theme::role_text_muted(),
        );
        let (said, colour) = match &failure {
            Some(failure) => (failure.as_str(), crate::theme::role_text_error()),
            None if app.shortcuts.desktop => (
                t("Add command… lets a key or Start run a program of your own."),
                theme::role_text_muted(),
            ),
            None => (
                t("Saved bindings reserve their keys while apps are closed. Refresh lists new actions."),
                theme::role_text_muted(),
            ),
        };
        b.wrapped(
            layout.detail_text,
            detail_line(),
            said,
            theme::small_size(),
            colour,
        );
        return;
    };
    let keys_left = match row.trigger.as_deref() {
        Some(trigger) => draw_keys(b.canvas, app, layout.detail_keys, trigger),
        None => layout.detail_keys.right(),
    };
    let name_width = (keys_left - layout.detail_name.x - scaled(16)).max(0);
    b.draw(
        Rect::new(
            layout.detail_name.x,
            layout.detail_name.y,
            name_width,
            layout.detail_name.height,
        ),
        Align::Left,
        name_of(row),
        theme::text_size(),
        crate::theme::role_text_strong(),
    );
    let pending = if app.super_escape.busy() && is_shutdown_key(row) {
        Some(t("Changing Super+Escape…").to_owned())
    } else if app.shortcuts.active.as_ref().is_some_and(|(job, _)| {
        matches!(job, Job::Change { application, id, .. } if application == &row.application && id == &row.id)
    }) {
        Some(t("Applying this shortcut choice…").to_owned())
    } else {
        None
    };
    let (said, colour) = if let Some(failure) = failure {
        (failure, crate::theme::role_text_error())
    } else if let Some(pending) = pending {
        (pending, theme::role_text_muted())
    } else if is_shutdown_key(row) {
        (
            app.super_escape
                .choice
                .map_or_else(String::new, |choice| choice.explanation().to_owned()),
            theme::role_text_muted(),
        )
    } else if row.kind == "fixed" {
        (
            t("This key always keeps this meaning.").to_owned(),
            theme::role_text_muted(),
        )
    } else {
        let (remark, trouble) = remark(row, app.shortcuts.desktop);
        let mut said = super::desktop_shortcuts::detail(row);
        if said.is_empty() {
            said = remark;
        }
        if let Some(note) = row.trigger.as_deref().and_then(|trigger| keys(trigger).1) {
            said = if said.is_empty() {
                note
            } else {
                format!("{said} · {note}")
            };
        }
        (
            said,
            if trouble {
                crate::theme::role_text_error()
            } else {
                theme::role_text_muted()
            },
        )
    };
    b.wrapped(
        layout.detail_text,
        detail_line(),
        &said,
        theme::small_size(),
        colour,
    );
    for c in layout
        .controls
        .iter()
        .filter(|c| matches!(c.target, Target::ShortcutAction(_, _)))
    {
        control(b, app, c);
    }
    if let Some(group) = &layout.super_escape {
        draw_super_escape(b, app, group);
    }
}

fn draw_super_escape(b: &mut Brush<'_, '_>, app: &App, group: &SuperEscape) {
    let style = RadioStyle::standard();
    for (index, (answer, offered)) in group.answers.iter().zip(Choice::ALL).enumerate() {
        let _control = seeddesk_app_drawing::shown_text::control();
        choice::radio_mark(
            b.canvas,
            answer.ring,
            app.super_escape.choice == Some(offered),
            app.button_state(Target::SuperEscape(index), true),
            &style,
        );
        b.text(answer.label, offered.label(), theme::role_text());
    }
}

pub fn inspect(app: &App, nodes: &mut Hierarchy, x: f64, y: f64) {
    inspect_with(app, &layout(app), &mut Hit { nodes, x, y });
}

pub(super) fn inspect_with(app: &App, l: &Layout, hit: &mut Hit<'_>) {
    let (x, y) = (hit.x, hit.y);
    let control = [DEFINITION, DRAW, HIT, ACTION];
    // The heading's catalogue key, which a message too long to carry its
    // details falls back to.
    let heading = if app.shortcuts.desktop {
        "Desktop shortcuts"
    } else {
        "Application shortcuts"
    };
    let domain = t(heading);
    if l.bar.press(x, y).is_some() {
        hit.nodes.push_rect(
            t("Shortcuts scrollbar"),
            "scrollbar",
            true,
            l.bar.track,
            &control,
        );
        return;
    }
    if l.filter_bar.press(x, y).is_some() {
        hit.nodes.push_rect(
            t("Scroll the groups of shortcuts"),
            "scrollbar",
            true,
            l.filter_bar.track,
            &control,
        );
        return;
    }
    if hit.leaf(l.search, "text-field", true, &control, || {
        if app.shortcuts.desktop {
            t("Search actions, places, commands and keys")
        } else {
            t("Search applications, actions and keys")
        }
    }) {
        return;
    }
    let in_filters = l.filters.holds(x, y);
    let in_detail = l.detail.holds(x, y);
    if in_filters {
        hit.group(
            l.filters,
            "group",
            t("Groups of shortcuts"),
            &[DEFINITION, DRAW],
        );
    }
    if in_detail {
        hit.group(l.detail, "group", t("Chosen shortcut"), &[DEFINITION, DRAW]);
    }
    if let Some(group) = l.super_escape.as_ref().filter(|g| g.group.holds(x, y)) {
        hit.group(
            group.group,
            choice::GROUP_ROLE,
            "Super+Escape",
            &[DEFINITION, DRAW],
        );
        if let Some((answer, offered)) = group
            .answers
            .iter()
            .zip(Choice::ALL)
            .find(|(answer, _)| answer.row.holds(x, y))
        {
            hit.nodes.push_rect(
                offered.label(),
                choice::ROLE,
                true,
                answer.row,
                &[DEFINITION, choice::DRAW, HIT, ACTION],
            );
        }
        return;
    }
    if let Some(c) = l.controls.iter().find(|c| c.visible.holds(x, y)) {
        let role = if matches!(c.target, Target::ShortcutFilter(_)) {
            "tab"
        } else {
            "button"
        };
        hit.nodes.push_rect(
            &c.label,
            role,
            app.button_state(c.target, true) != seeddesk_ui::ButtonState::Disabled,
            c.visible,
            &control,
        );
        return;
    }
    if in_filters || in_detail || !l.viewport.holds(x, y) {
        return;
    }
    hit.group(l.viewport, "group", domain, &[DEFINITION, DRAW]);
    match l.items.iter().find(|(_, r)| r.holds(x, y)) {
        Some((Item::Entry(index), r)) => {
            let row = &app.shortcuts.rows[*index];
            hit.nodes.push_rect(
                message(
                    "shortcut-row-details",
                    &[
                        ("label", row.label()),
                        ("description", name_of(row)),
                        ("trigger", row.trigger.as_deref().unwrap_or(t("Unbound"))),
                        (
                            "enabled",
                            if row.enabled {
                                t("Enabled")
                            } else {
                                t("Disabled")
                            },
                        ),
                        ("registration", super::desktop_shortcuts::status(row)),
                    ],
                    heading,
                    &format!(
                        "{}\n{}\n{}",
                        row.label(),
                        name_of(row),
                        row.trigger.as_deref().unwrap_or(t("Unbound")),
                    ),
                ),
                "button",
                true,
                r.intersect(l.viewport),
                &control,
            );
        }
        Some((Item::Heading { label, .. }, r)) => {
            hit.nodes
                .push_rect(label, "heading", false, r.intersect(l.viewport), &[DRAW]);
        }
        None => {}
    }
}

/// Inventory metadata is attached only to rectangles returned by the actual
/// point provider. The point schema and the painter keep their existing boxes.
pub fn inventory_control_id(
    app: &App,
    node: &seeddesk_app_drawing::widget::WidgetNode,
) -> Option<String> {
    app.shortcuts
        .open
        .then(|| layout(app))
        .and_then(|l| inventory_control_id_with(app, &l, node))
}

pub(super) fn inventory_control_id_with(
    app: &App,
    l: &Layout,
    node: &seeddesk_app_drawing::widget::WidgetNode,
) -> Option<String> {
    use seeddesk_app_drawing::widget::WidgetRegion;
    if !app.shortcuts.open {
        return None;
    }
    if let Some(group) = &l.super_escape {
        if node.role == choice::GROUP_ROLE && node.region == WidgetRegion::logical(group.group) {
            return Some("super-escape".to_owned());
        }
        if node.role == choice::ROLE {
            return group
                .answers
                .iter()
                .zip(Choice::ALL)
                .find(|(answer, _)| node.region == WidgetRegion::logical(answer.row))
                .map(|(_, offered)| format!("super-escape/{}", offered.key()));
        }
    }
    if node.role == "text-field" && node.region == WidgetRegion::logical(l.search) {
        return Some("shortcut-search".to_owned());
    }
    if matches!(node.role, "button" | "tab") {
        for control in &l.controls {
            if node.region != WidgetRegion::logical(control.visible) {
                continue;
            }
            match control.target {
                Target::ShortcutAction(index, operation) => {
                    let row = &app.shortcuts.rows[index];
                    let name = match super::desktop_shortcuts::operation_name(row, operation)? {
                        "remove-command" => "remove",
                        name => name,
                    };
                    return row.control_id(name);
                }
                Target::ShortcutFilter(index) => return Some(format!("shortcut-filter/{index}")),
                Target::AddCommand => return Some("add-command".to_owned()),
                Target::ShortcutRefresh => return Some("shortcut-refresh".to_owned()),
                _ => {}
            }
        }
        for (item, rectangle) in &l.items {
            if let Item::Entry(index) = item {
                if node.region == WidgetRegion::logical(rectangle.intersect(l.viewport)) {
                    return app.shortcuts.rows[*index].control_id("row");
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    fn reply(rows: usize, next: Option<usize>) -> Reply {
        Reply {
            version: 1,
            revision: None,
            rows: vec![Row::default(); rows],
            application: None,
            reason: None,
            next,
        }
    }

    fn app_row(application: &str, id: &str) -> Row {
        Row {
            application: application.into(),
            id: id.into(),
            ..Row::default()
        }
    }

    fn reason_text(page: &Page) -> Option<String> {
        page.reason.as_ref().map(Failure::render)
    }

    fn controlled(
        page: &mut Page,
    ) -> seeddesk_settings_ui::test_support::ControlledLane<Job, Result<Reply, Failure>> {
        let sent = seeddesk_settings_ui::test_support::ControlledLane::new();
        page.starter = Some(sent.starter());
        sent
    }

    fn click_rect(app: &mut App, area: Rect) {
        let (x, y) = (f64::from(area.centre_x()), f64::from(area.centre_y()));
        app.press(x, y);
        app.release(x, y);
    }
    #[test]
    fn query_collects_every_bounded_page_and_rejects_nonprogress() {
        let all = collect_pages(|offset| {
            let end = (offset + 16).min(117);
            Ok(reply(end - offset, (end < 117).then_some(end)))
        })
        .unwrap();
        assert_eq!(all.rows.len(), 117);
        let mut calls = 0;
        assert!(collect_pages(|_| {
            calls += 1;
            Ok(reply(16, Some(16)))
        })
        .is_err());
        assert_eq!(calls, 2);
        assert!(collect_pages(|_| Ok(reply(0, Some(0)))).is_err());
    }
    #[test]
    fn status_queries_are_nonblocking_owned_until_drained_and_paced_from_completion() {
        let now = Instant::now();
        let mut page = Page {
            open: true,
            rows: vec![Row {
                application: "a".into(),
                id: "one".into(),
                enabled: true,
                ..Row::default()
            }],
            ..Page::default()
        };
        assert!(!page.poll_status_with(now, || panic!("not due yet")));
        let (send, receive) = mpsc::sync_channel(1);
        assert!(page.poll_status_with(now + STATUS_INTERVAL, || receive));
        assert!(page.status_work.is_busy());
        assert!(
            !page.poll_status_with(now + Duration::from_secs(40), || panic!(
                "no duplicate observer"
            ))
        );
        // A foreground change invalidates the reply without abandoning its
        // still running worker, even when the page is hidden meanwhile.
        page.revision = Arc::new(());
        page.rows[0].enabled = false;
        page.open = false;
        send.send(Ok(Reply {
            rows: vec![Row {
                enabled: true,
                ..page.rows[0].clone()
            }],
            ..reply(0, None)
        }))
        .unwrap();
        let completed = now + Duration::from_secs(41);
        assert!(page.poll_status_with(completed, || panic!("hidden page only drains")));
        assert!(!page.rows[0].enabled);
        assert!(!page.status_work.is_busy());
        page.open = true;
        assert!(!page.poll_status_with(completed, || panic!("no catch-up burst")));
        let (send, receive) = mpsc::sync_channel(1);
        page.poll_status_with(completed + STATUS_INTERVAL, || receive);
        let old = page.rows[0].clone();
        send.send(Ok(Reply {
            rows: vec![
                Row {
                    live: true,
                    ..old.clone()
                },
                Row {
                    id: "new".into(),
                    ..old
                },
            ],
            ..reply(0, None)
        }))
        .unwrap();
        page.poll_status_with(completed + STATUS_INTERVAL, || panic!("one terminal reply"));
        assert_eq!(page.rows.len(), 1);
        assert!(page.rows[0].live);
    }

    fn deliver_status(page: &mut Page, now: Instant, answer: Result<Reply, Failure>) {
        let (send, receive) = mpsc::sync_channel(1);
        page.status_due = Some(now);
        page.poll_status_with(now, || receive);
        send.send(answer).unwrap();
        page.poll_status_with(now, || panic!("completion cannot start another observer"));
    }

    #[test]
    fn recovered_status_clears_its_own_failure_and_preserves_foreground_refusals() {
        let now = Instant::now();
        let mut page = Page {
            open: true,
            rows: vec![Row::default()],
            ..Page::default()
        };
        deliver_status(&mut page, now, Err("offline".into()));
        assert!(reason_text(&page).unwrap().contains("offline"));
        assert!(page.reason_from_status);
        deliver_status(&mut page, now, Ok(reply(1, None)));
        assert!(page.reason.is_none());
        assert!(!page.reason_from_status);

        deliver_status(&mut page, now, Err("offline".into()));
        let mut status = reply(1, None);
        status.reason = Some("Still checking".into());
        deliver_status(&mut page, now, Ok(status));
        assert_eq!(reason_text(&page).as_deref(), Some("Still checking"));
        deliver_status(&mut page, now, Ok(reply(1, None)));
        assert!(page.reason.is_none());

        crate::keyboard::service::stand_a_desktop_up(|_| {
            Ok(
            br#"{"version":1,"rows":[],"application":null,"next":null,"reason":"Finish the desktop dialog before changing shortcuts."}"#.to_vec()
        )
        });
        page.change(0, 2);
        assert!(!page.reason_from_status);
        deliver_status(&mut page, now, Ok(reply(1, None)));
        assert_eq!(
            reason_text(&page).as_deref(),
            Some("Finish the desktop dialog before changing shortcuts.")
        );
    }

    #[test]
    fn foreground_changes_wait_for_status_and_coalesce_only_unsent_identity() {
        let now = Instant::now();
        let row = Row {
            enabled: true,
            ..app_row("a", "one")
        };
        let mut page = Page {
            open: true,
            rows: vec![row.clone()],
            ..Page::default()
        };
        let sent = controlled(&mut page);
        let (observe, receive) = mpsc::sync_channel(1);
        page.status_due = Some(now);
        page.poll_status_with(now, || receive);
        page.change(0, 2);
        page.change(0, 1);
        page.change(0, 2);
        assert!(sent.is_empty(), "observer's worker still owns admission");
        observe
            .send(Ok(Reply {
                rows: vec![Row {
                    live: true,
                    ..row.clone()
                }],
                ..reply(0, None)
            }))
            .unwrap();
        page.poll_status_with(now, || panic!("foreground has precedence"));
        assert!(
            !page.rows[0].live,
            "superseded observer cannot restore status"
        );
        assert_eq!(sent.len(), 1);
        sent.with_calls(|calls| {
            assert!(matches!(&calls[0].0, Job::Change { operation, .. } if operation == "disable"));
        });
        page.change(0, 1);
        page.change(0, 2);
        page.change(0, 1);
        sent.reply(
            0,
            Ok(Reply {
                rows: vec![Row {
                    enabled: false,
                    ..row.clone()
                }],
                ..reply(0, None)
            }),
        );
        page.poll_status_with(now, || panic!("queued mutation"));
        assert!(
            page.rows[0].enabled,
            "superseded mutation does not replace latest intent"
        );
        assert_eq!(sent.len(), 2);
        sent.with_calls(|calls| {
            assert!(
                matches!(&calls[1].0, Job::Change { application, id, operation } if application == "a" && id == "one" && operation == "enable")
            );
        });
        sent.clear();
        page.poll_status_with(now, || panic!("no observer due"));
        assert_eq!(
            page.work().unwrap().state,
            seeddesk_app_ui::inventory::WorkState::Failed
        );
    }
    #[test]
    fn requested_application_opens_only_when_its_shortcut_exists() {
        for present in [false, true] {
            let mut page = Page {
                scroll: ScrollView::at(123),
                ..Page::default()
            };
            let pending = controlled(&mut page);
            page.show_application("requested");
            pending.reply_last(Ok(Reply {
                rows: vec![app_row(if present { "requested" } else { "other" }, "one")],
                ..reply(0, None)
            }));
            page.drain_foreground();
            assert_eq!(page.open, present);
            assert_eq!(page.scroll.offset(), if present { 0 } else { 123 });
            assert_eq!(
                page.selected.is_some(),
                present,
                "the requested application's action is the chosen one"
            );
            assert_eq!(
                page.filter,
                if present {
                    Filter::Group("requested".into())
                } else {
                    Filter::All
                }
            );
        }
    }
    #[test]
    fn a_refused_shortcut_stays_visible_while_another_control_is_pending() {
        for transport in [false, true] {
            let mut page = Page {
                rows: vec![app_row("a", "one"), app_row("a", "two")],
                ..Page::default()
            };
            let sent = controlled(&mut page);
            page.change(0, 2);
            page.change(1, 2);
            let answer = if transport {
                Err("Connection lost".into())
            } else {
                Ok(Reply {
                    reason: Some("Change refused".into()),
                    ..reply(0, None)
                })
            };
            sent.reply(0, answer);
            page.drain_foreground();
            assert_eq!(sent.len(), 2);
            assert_eq!(
                reason_text(&page).as_deref(),
                Some(if transport {
                    "Connection lost"
                } else {
                    "Change refused"
                })
            );
        }
    }
    use crate::keyboard::app::View;
    use crate::keyboard::fixture::shortcut_app;

    fn desktop_row(
        id: &str,
        description: &str,
        group: &str,
        kind: &str,
        trigger: Option<&str>,
    ) -> Row {
        Row {
            application: super::super::desktop_shortcuts::CATEGORY.into(),
            application_label: if group == "places" {
                "Settings".into()
            } else {
                String::new()
            },
            id: id.into(),
            description: description.into(),
            trigger: trigger.map(str::to_owned),
            enabled: trigger.is_some(),
            live: true,
            kind: kind.into(),
            group: group.into(),
            ..Row::default()
        }
    }

    fn desktop_rows() -> Vec<Row> {
        let mut rows = vec![
            desktop_row("close", "Close window", "window", "desktop", Some("Alt+F4")),
            desktop_row(
                "maximize",
                "Maximize or restore window",
                "window",
                "desktop",
                None,
            ),
            desktop_row(
                "arrange-left",
                "Arrange window to the left",
                "window",
                "desktop",
                Some("Super+Left (key position)"),
            ),
            desktop_row(
                "desktop-2",
                "Switch to desktop 2",
                "desktops",
                "desktop",
                Some("Super+F2 (key position)"),
            ),
            desktop_row("shut-down", "Shut down", "session", "desktop", None),
            desktop_row(
                "lock",
                "Lock",
                "session",
                "desktop",
                Some("Super+L (key position)"),
            ),
            desktop_row(
                "shutdown",
                "Shut down",
                "session",
                "fixed",
                Some("Super+Escape (key position)"),
            ),
            desktop_row(
                "open-settings--keyboard",
                "Keyboard layouts",
                "places",
                "desktop",
                None,
            ),
            desktop_row(
                "app/seedterm",
                "SeedTerm",
                "programs",
                "launch",
                Some("Super+Q"),
            ),
            desktop_row(
                "screen-reader",
                "Turn the screen reader on or off",
                "fixed",
                "fixed",
                Some("Super+Alt+S"),
            ),
            desktop_row(
                "command-1",
                "Example",
                "commands",
                "command",
                Some("Ctrl+F9"),
            ),
        ];
        rows[10].command = "firefox --new-window https://example.org".into();
        rows[2].problem = Some("This combination is assigned to Lock.".into());
        rows
    }

    fn desktop_tab() -> App {
        let mut app = shortcut_app(View::DesktopShortcuts);
        app.resized(1000, 700);
        app.shortcuts.rows = desktop_rows();
        app
    }

    fn entries(app: &App) -> Vec<String> {
        app.shortcuts
            .items()
            .into_iter()
            .map(|item| match item {
                Item::Heading { label, count } => format!("# {label} {count}"),
                Item::Entry(index) => app.shortcuts.rows[index].id.clone(),
            })
            .collect()
    }

    #[test]
    fn the_desktop_list_groups_its_actions_and_the_filters_narrow_it() {
        let mut app = desktop_tab();
        assert_eq!(
            entries(&app),
            [
                "# My commands 1",
                "command-1",
                "# Window 3",
                "arrange-left",
                "close",
                "maximize",
                "# Desktops 1",
                "desktop-2",
                "# Session 3",
                "lock",
                "shut-down",
                "shutdown",
                "# Settings 1",
                "open-settings--keyboard",
                "# Programs 1",
                "app/seedterm",
                "# Fixed keys 1",
                "screen-reader",
            ]
        );
        let filters = app.shortcuts.filters();
        assert_eq!(filters[0], (Filter::All, "Everything".to_owned(), 11));
        assert_eq!(
            filters[1],
            (Filter::Assigned, "Assigned keys".to_owned(), 8)
        );
        let assigned = filters
            .iter()
            .position(|f| f.0 == Filter::Assigned)
            .unwrap();
        app.shortcuts.choose_filter(assigned);
        assert!(!entries(&app).contains(&"maximize".to_owned()));
        assert!(entries(&app).contains(&"screen-reader".to_owned()));
        let window = filters
            .iter()
            .position(|f| f.0 == Filter::Group("window".into()))
            .unwrap();
        app.shortcuts.choose_filter(window);
        assert_eq!(
            entries(&app),
            ["# Window 3", "arrange-left", "close", "maximize"]
        );
        app.shortcuts.choose_filter(0);
        app.shortcuts.query.set("F4");
        assert_eq!(entries(&app), ["# Window 1", "close"]);
        app.shortcuts.query.set("example.org");
        assert_eq!(entries(&app), ["# My commands 1", "command-1"]);
        app.shortcuts.query.set("nothing like it");
        assert!(entries(&app).is_empty());
        assert_eq!(
            name_of(&app.shortcuts.rows[6]),
            "Super+Escape shutdown key",
            "the fixed key is told apart from the Shut down action beside it"
        );
    }

    #[test]
    fn keys_are_read_out_of_the_desktops_words() {
        assert_eq!(
            keys("Ctrl+Shift+K"),
            (vec!["Ctrl".into(), "Shift".into(), "K".into()], None)
        );
        assert_eq!(
            keys("Super+F1 (key position)"),
            (
                vec!["Super".into(), "F1".into()],
                Some("key position".into())
            )
        );
        assert_eq!(keys("Ctrl++"), (vec!["Ctrl".into(), "+".into()], None));
        assert_eq!(keys("Super tap"), (vec!["Super tap".into()], None));
        assert_eq!(
            keys("Alt+Tab (Shift reverses)"),
            (
                vec!["Alt".into(), "Tab".into()],
                Some("Shift reverses".into())
            )
        );
    }

    #[test]
    fn the_desktop_list_draws_its_groups_the_chosen_row_and_its_buttons() {
        let mut app = desktop_tab();
        for (width, height, chosen) in [
            (1000, 700, "close"),
            (1280, 800, "shutdown"),
            (760, 500, "command-1"),
        ] {
            app.resized(width, height);
            let index = app
                .shortcuts
                .rows
                .iter()
                .position(|r| r.id == chosen)
                .unwrap();
            app.shortcuts.select(Some(index));
            let l = layout(&app);
            for r in l
                .controls
                .iter()
                .map(|c| c.visible)
                .chain(l.items.iter().map(|(_, r)| r.intersect(l.viewport)))
                .chain([l.detail, l.search])
            {
                assert!(
                    r.x >= 0 && r.y >= 0 && r.right() <= width && r.bottom() <= height,
                    "{r:?}"
                );
            }
            if chosen == "shutdown" {
                assert_eq!(l.super_escape.as_ref().map(|g| g.answers.len()), Some(3));
            } else {
                assert!(l
                    .controls
                    .iter()
                    .any(|c| c.target == Target::ShortcutAction(index, 0)));
            }
            seeddesk_settings_ui::test_support::Frame::render(width, height, 1, |canvas| {
                crate::keyboard::paint::frame(canvas, &app);
            })
            .keep(seeddesk_app_media::frame_png::keep);
        }
    }

    #[test]
    fn asynchronous_refresh_cannot_redirect_a_pressed_shortcut() {
        let mut app = shortcut_app(View::AppShortcuts);
        app.shortcuts.rows = vec![app_row("z", "one")];
        app.shortcuts.select(Some(0));
        let sent = controlled(&mut app.shortcuts);
        let control = layout(&app)
            .controls
            .into_iter()
            .find(|c| c.target == Target::ShortcutAction(0, 0))
            .unwrap();
        let (x, y) = (
            f64::from(control.rectangle.x + 1),
            f64::from(control.rectangle.y + 1),
        );
        app.press(x, y);
        app.shortcuts.refresh(false);
        sent.reply(
            0,
            Ok(Reply {
                rows: vec![app_row("a", "other")],
                ..reply(0, None)
            }),
        );
        app.shortcuts.poll_status(Instant::now());
        app.release(x, y);
        assert_eq!(
            sent.len(),
            1,
            "replacement row never receives the earlier press"
        );
    }

    #[test]
    fn registration_status_never_moves_or_changes_an_action_control() {
        let mut app = shortcut_app(View::AppShortcuts);
        app.shortcuts.rows.push(Row {
            application: "fixture".into(),
            id: "talk".into(),
            description: "Push to talk".into(),
            enabled: true,
            live: true,
            ..Row::default()
        });
        app.shortcuts.select(Some(0));
        let before = layout(&app).controls;
        app.shortcuts.rows[0].live = false;
        app.shortcuts.rows[0].problem = Some("Choose a different combination.".into());
        let after = layout(&app).controls;
        assert_eq!(before.len(), after.len());
        for (before, after) in before.iter().zip(after.iter()) {
            assert_eq!(before.target, after.target);
            assert_eq!(before.rectangle, after.rectangle);
            assert_eq!(before.label, after.label);
            assert_eq!(
                target(
                    &app,
                    f64::from(after.rectangle.x + 2),
                    f64::from(after.rectangle.y + 2)
                ),
                Some(after.target)
            );
        }
        assert!(after.iter().any(|c| c.label == "Forget permission"));
    }

    fn many_rows(app: &mut App, count: usize) {
        app.shortcuts.rows = (0..count)
            .map(|i| Row {
                application: "fixture".into(),
                id: format!("{i:03}"),
                description: format!("Action {i:03}"),
                trigger: (i % 3 == 0).then(|| format!("Ctrl+F{}", i % 12 + 1)),
                enabled: true,
                live: true,
                ..Row::default()
            })
            .collect();
    }

    /// More groups than fit are scrolled to, dragged to or brought into view, and none is dropped.
    #[test]
    fn every_group_of_a_low_window_is_reached() {
        let mut app = crate::keyboard::fixture::shortcut_app(View::AppShortcuts);
        app.shortcuts.open = true;
        app.shortcuts.rows = (0..30)
            .map(|i| app_row(&format!("app-{i:02}"), "talk"))
            .collect();
        app.resized(850, 582);
        let wanted = app.shortcuts.filters().len();
        assert_eq!(wanted, 32);
        let placed = layout(&app);
        assert!(placed.filter_bar.is_shown());
        assert!(placed.filter_bar.track.x >= placed.filters.right());
        assert!(placed.filter_bar.track.right() <= placed.viewport.x);

        let shown = |app: &App| {
            (layout(app).controls.iter())
                .filter_map(|c| match c.target {
                    Target::ShortcutFilter(at) if c.visible == c.rectangle => Some(at),
                    _ => None,
                })
                .collect::<std::collections::BTreeSet<_>>()
        };
        let mut seen = shown(&app);
        let (x, y) = placed.filters.middle();
        while app.scroll_at(x, y, 1) {
            seen.extend(shown(&app));
        }
        assert_eq!(seen.len(), wanted);
        assert_eq!(app.shortcuts.scroll.offset(), 0, "the list stayed");
        assert!(app.scroll_at(x, y, -1_000));

        let (x, y) = layout(&app).filter_bar.thumb.middle();
        assert_eq!(target(&app, x, y), Some(Target::FilterScrollbar));
        app.press(x, y);
        app.pointer_moved(x, f64::from(placed.filters.bottom()));
        app.release(x, y);
        assert!(shown(&app).contains(&(wanted - 1)));

        app.shortcuts.filter = Filter::Group("app-00".into());
        app.shortcuts.filter_chosen = true;
        assert!(app.reveal_filter());
        assert!(shown(&app).contains(&2));
        assert!(!app.reveal_filter(), "once");
    }

    #[test]
    fn the_arrows_walk_the_chosen_row_and_keep_it_on_the_window_at_the_largest_text() {
        use seeddesk_ui::appearance::{self, TextSize};
        let mut snapshot = appearance::current();
        snapshot.preferences.text_size = TextSize::LARGEST;
        let _restore = seeddesk_settings_ui::test_support::AppearanceGuard::adopt(snapshot);
        let mut app = shortcut_app(View::AppShortcuts);
        app.resized(1024, 622);
        many_rows(&mut app, 128);
        assert!(layout(&app).bar.is_shown());
        let none = seeddesk_settings_ui::test_support::PLAIN;
        for step in 0..60 {
            assert!(app.key(super::super::app::Key::Down, none, None));
            let chosen = app.shortcuts.selected_index().unwrap();
            assert_eq!(chosen, step, "the walk goes down the list in order");
            let l = layout(&app);
            let (_, rectangle) = l
                .items
                .iter()
                .find(|(item, _)| *item == Item::Entry(chosen))
                .expect("the chosen row is on the window");
            assert_eq!(rectangle.intersect(l.viewport), *rectangle);
        }
        let sent = seeddesk_settings_ui::test_support::ControlledLane::new();
        app.shortcuts.starter = Some(sent.starter());
        assert!(app.key(super::super::app::Key::Enter, none, None));
        sent.with_calls(|calls| {
            assert!(matches!(
                calls.first().map(|(job, _)| job),
                Some(Job::Change { id, operation, .. }) if id == "059" && operation == "change"
            ));
        });
        let l = layout(&app);
        let x = f64::from(l.bar.track.centre_x());
        let y = f64::from(l.bar.track.bottom() - 1);
        let before = app.shortcuts.scroll.offset();
        app.press(x, y);
        app.pointer_moved(x, y);
        app.release(x, y);
        assert!(app.shortcuts.scroll.offset() > before);
    }

    #[test]
    fn the_hidden_part_of_a_straddling_row_receives_no_press() {
        let mut app = shortcut_app(View::AppShortcuts);
        app.resized(900, 500);
        many_rows(&mut app, 40);
        let l = layout(&app);
        let (item, rectangle) = l
            .items
            .iter()
            .find(|(_, r)| r.bottom() > l.viewport.bottom())
            .cloned()
            .expect("a row runs past the bottom of the list");
        let Item::Entry(_) = item else {
            panic!("the straddling line is a row")
        };
        let (x, y) = (
            f64::from(rectangle.x + 4),
            f64::from(l.viewport.bottom() + 1),
        );
        assert!(rectangle.holds(x, y));
        assert!(!matches!(target(&app, x, y), Some(Target::ShortcutRow(_))));
    }

    #[test]
    fn the_inventory_reports_every_row_and_button_drawn() {
        let mut app = shortcut_app(View::AppShortcuts);
        app.resized(900, 500);
        many_rows(&mut app, 40);
        app.shortcuts.select(Some(1));
        let last = extent(&app).furthest();
        for offset in [0, last / 2, last] {
            app.shortcuts.scroll.set(offset, extent(&app));
            let l = layout(&app);
            let inventory = super::super::inspect::inventory(&app, 4096);
            assert!(inventory.nodes_complete);
            for c in l
                .controls
                .iter()
                .filter(|c| !matches!(c.target, Target::SuperEscape(_)))
            {
                assert!(
                    inventory
                        .nodes
                        .iter()
                        .any(|n| matches!(n.role, "button" | "tab")
                            && n.label == c.label
                            && n.region
                                == seeddesk_app_drawing::widget::WidgetRegion::logical(c.visible)),
                    "{} at {offset}",
                    c.label
                );
            }
            for (item, r) in &l.items {
                if let Item::Entry(index) = item {
                    let visible = r.intersect(l.viewport);
                    assert!(
                        inventory.nodes.iter().any(|n| n.role == "button"
                            && n.region
                                == seeddesk_app_drawing::widget::WidgetRegion::logical(visible)
                            && n.control_id == app.shortcuts.rows[*index].control_id("row")),
                        "row {index} at {offset}"
                    );
                }
            }
            seeddesk_settings_ui::test_support::Frame::render(app.width, app.height, 1, |canvas| {
                draw(canvas, &app);
            })
            .keep(seeddesk_app_media::frame_png::keep);
        }
    }

    fn stand_a_super_escape_desktop_up(
        kept: Choice,
    ) -> std::rc::Rc<std::cell::RefCell<Vec<serde_json::Value>>> {
        let asked = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let kept = std::cell::Cell::new(kept);
        let heard = asked.clone();
        crate::keyboard::service::stand_a_desktop_up(move |body| {
            let request: serde_json::Value = serde_json::from_slice(body).unwrap();
            if request["service"] != "shutdown_shortcut" {
                return Err("not about Super+Escape".to_owned());
            }
            if let Some(choice) = request["choice"].as_str() {
                kept.set(
                    Choice::ALL
                        .into_iter()
                        .find(|known| known.key() == choice)
                        .unwrap(),
                );
            }
            heard.borrow_mut().push(request);
            Ok(crate::keyboard::shutdown_shortcut::answer(kept.get()))
        });
        asked
    }

    fn choose_shutdown_key(app: &mut App) {
        let index = app
            .shortcuts
            .rows
            .iter()
            .position(|r| r.id == "shutdown")
            .unwrap();
        let (_, rectangle) = layout(app)
            .items
            .into_iter()
            .find(|(item, _)| *item == Item::Entry(index))
            .expect("the shutdown key is on the list");
        click_rect(app, rectangle);
        assert_eq!(app.shortcuts.selected_index(), Some(index));
    }

    #[test]
    fn pressing_an_answer_tells_the_desktop_and_shows_what_it_kept() {
        let asked = stand_a_super_escape_desktop_up(Choice::Ask);
        let mut app = desktop_tab();
        app.super_escape.refresh();
        assert_eq!(
            app.super_escape.choice,
            Some(Choice::Ask),
            "opening reads it"
        );
        choose_shutdown_key(&mut app);
        let group = layout(&app)
            .super_escape
            .expect("its answers stand under the list");
        for answer in &group.answers {
            assert!(answer.row.right() <= app.width && answer.row.bottom() <= app.height);
        }
        click_rect(&mut app, group.answers[0].row);
        assert_eq!(app.super_escape.choice, Some(Choice::Immediate));
        assert_eq!(
            asked.borrow().last(),
            Some(&serde_json::json!({
                "operation": "set",
                "service": "shutdown_shortcut",
                "version": 1,
                "choice": "immediate",
            }))
        );
        let table = app.command_table();
        let named = |name: &str| seeddesk_settings_ui::test_support::command_by_name(&table, name);
        assert!(named("Super+Escape: Immediate").checked);
        assert!(!named("Super+Escape: Ask").checked);
        let off = named("Super+Escape: Off").action;
        assert!(app.run_table_command(off));
        assert_eq!(app.super_escape.choice, Some(Choice::Off));
    }

    #[test]
    fn the_inventory_reports_each_answer_and_which_is_in_force() {
        stand_a_super_escape_desktop_up(Choice::Off);
        let mut app = desktop_tab();
        app.super_escape.refresh();
        choose_shutdown_key(&mut app);
        let inventory = crate::keyboard::inspect::inventory(&app, 512);
        let answers = inventory
            .nodes
            .iter()
            .filter(|node| node.role == choice::ROLE)
            .map(|node| {
                (
                    node.label.as_str(),
                    node.interaction.checked,
                    node.control_id.as_deref(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            answers,
            [
                ("Immediate", Some(false), Some("super-escape/immediate")),
                ("Ask", Some(false), Some("super-escape/ask")),
                ("Off", Some(true), Some("super-escape/off")),
            ]
        );
        assert!(inventory
            .nodes
            .iter()
            .any(|node| node.role == choice::GROUP_ROLE
                && node.label == "Super+Escape"
                && node.control_id.as_deref() == Some("super-escape")));
    }

    #[test]
    fn desktop_rows_offer_restore_and_launch_removal_without_portal_status() {
        let mut app = shortcut_app(View::DesktopShortcuts);
        app.shortcuts.rows = vec![Row {
            application: super::super::desktop_shortcuts::CATEGORY.into(),
            id: "close".into(),
            description: "Close window".into(),
            kind: "desktop".into(),
            live: true,
            save_status: Some("saving".into()),
            ..Row::default()
        }];
        app.shortcuts.select(Some(0));
        let current = layout(&app);
        assert!(current
            .controls
            .iter()
            .any(|c| c.label == "Restore default"));
        assert!(!current
            .controls
            .iter()
            .any(|c| c.label == "Forget permission"));
        assert_eq!(
            super::super::desktop_shortcuts::status(&app.shortcuts.rows[0]),
            "Available"
        );
        assert!(super::super::desktop_shortcuts::detail(&app.shortcuts.rows[0]).contains("saving"));
        app.shortcuts.rows[0].kind = "launch".into();
        assert!(layout(&app)
            .controls
            .iter()
            .any(|c| c.label == "Remove binding"));
        app.shortcuts.rows[0].kind = "fixed".into();
        assert!(!layout(&app)
            .controls
            .iter()
            .any(|c| matches!(c.target, Target::ShortcutAction(..))));
        assert!(app
            .command_table()
            .commands
            .iter()
            .filter(|c| c.name.contains("Close window"))
            .all(|c| !c.enabled));
    }

    #[test]
    fn the_desktop_list_is_read_again_only_while_a_save_waits() {
        let mut page = Page {
            open: true,
            desktop: true,
            rows: vec![desktop_row(
                "close",
                "Close window",
                "window",
                "desktop",
                Some("Alt+F4"),
            )],
            ..Page::default()
        };
        let asked = std::rc::Rc::new(std::cell::Cell::new(0));
        let count = asked.clone();
        let now = Instant::now();
        let start = || {
            count.set(count.get() + 1);
            mpsc::sync_channel(1).1
        };
        assert!(!page.poll_status_with(now, start));
        assert!(!page.poll_status_with(now + Duration::from_secs(5), start));
        assert_eq!(asked.get(), 0);
        assert_eq!(page.status_wait(now + Duration::from_secs(5)), None);
        page.status_due = Some(now);
        assert_eq!(page.status_wait(now + Duration::from_secs(5)), None);
        page.status_due = None;
        page.rows[0].save_status = Some("saving".into());
        page.poll_status_with(now + Duration::from_secs(10), start);
        assert_eq!(
            page.status_wait(now + Duration::from_secs(10)),
            Some(STATUS_INTERVAL)
        );
        page.poll_status_with(now + Duration::from_secs(12), start);
        assert_eq!(asked.get(), 1);
    }

    #[test]
    fn desktop_refresh_names_its_domain_and_a_stale_response_cannot_change_the_new_view() {
        let mut page = Page {
            open: true,
            desktop: true,
            ..Page::default()
        };
        let (send, receive) = mpsc::sync_channel(1);
        let receive = std::cell::RefCell::new(Some(receive));
        page.starter = Some(Box::new(move |job| {
            assert!(
                matches!(job,Job::Refresh {application:Some(ref a),..} if a==super::super::desktop_shortcuts::CATEGORY)
            );
            receive.borrow_mut().take().unwrap()
        }));
        page.refresh(false);
        page.desktop = false;
        page.revision = Arc::new(());
        let mut old = reply(1, None);
        old.rows[0].application = super::super::desktop_shortcuts::CATEGORY.into();
        send.send(Ok(old)).unwrap();
        page.drain_foreground();
        assert!(
            page.rows.is_empty(),
            "an old desktop answer populated the portal view"
        );
    }

    #[test]
    fn only_a_desktop_change_waits_for_the_person() {
        let desktop = serde_json::json!({"application": super::super::desktop_shortcuts::CATEGORY});
        let application = serde_json::json!({"application": "org.example.Talk"});
        assert!(super::answers_after_person("change", &desktop));
        assert!(!super::answers_after_person("change", &application));
        assert!(!super::answers_after_person("disable", &desktop));
        assert!(!super::answers_after_person("query", &desktop));
    }

    #[test]
    fn desktop_pagination_accepts_more_than_portal_permissions_and_rejects_mixed_revisions() {
        let mut calls = 0;
        let answer = collect_pages(|offset| {
            calls += 1;
            let mut p = reply(16, (offset + 16 < 160).then_some(offset + 16));
            for (index, row) in p.rows.iter_mut().enumerate() {
                row.application = super::super::desktop_shortcuts::CATEGORY.into();
                row.id = (offset + index).to_string();
            }
            p.revision = Some(7);
            Ok(p)
        })
        .unwrap();
        assert_eq!(answer.rows.len(), 160);
        assert_eq!(calls, 10);
        assert!(collect_pages(|offset| {
            let mut p = reply(16, (offset == 0).then_some(16));
            for row in &mut p.rows {
                row.application = super::super::desktop_shortcuts::CATEGORY.into();
            }
            p.revision = Some(if offset == 0 { 7 } else { 8 });
            Ok(p)
        })
        .is_err());
    }

    #[test]
    fn the_desktop_shortcuts_section_shows_their_own_tab_and_no_other() {
        let asked = recording_desktop(
            serde_json::json!([{
                "application": super::super::desktop_shortcuts::CATEGORY, "id": "lock",
                "description": "Lock desktop", "trigger": "Super+L", "kind": "desktop",
                "enabled": true, "revoked": false, "live": true, "problem": null
            }]),
            |_| None,
        );
        let ask = crate::activation::Show {
            section: crate::activation::SECTION_DESKTOP_SHORTCUTS.into(),
            device: None,
        };
        let mut desktop = crate::keyboard::adapter::KeyboardPage::from_test_app(shortcut_app(
            View::DesktopShortcuts,
        ));
        assert!(crate::page::Page::show(&mut desktop, &ask));
        let app = desktop.test_app();
        assert!(app.shortcuts.open && app.shortcuts.desktop);
        assert_eq!(app.shortcuts.rows.len(), 1);
        assert!(asked
            .borrow()
            .iter()
            .any(|call| call["service"] == "application_shortcuts"
                && call["application"] == super::super::desktop_shortcuts::CATEGORY));
        let mut applications =
            crate::keyboard::adapter::KeyboardPage::from_test_app(shortcut_app(View::AppShortcuts));
        assert!(!crate::page::Page::show(&mut applications, &ask));
    }

    #[test]
    fn restoring_a_default_requests_the_declared_identity() {
        let asked = recording_desktop(
            serde_json::json!([{
                "application": super::super::desktop_shortcuts::CATEGORY, "id": "close",
                "description": "Close window", "trigger": "Ctrl+K", "kind": "desktop",
                "enabled": true, "revoked": false, "live": true, "problem": null
            }]),
            |_| None,
        );
        let mut app = open_desktop_tab();
        assert_eq!(app.shortcuts.rows.len(), 1);
        app.shortcuts.select(Some(0));
        press_control(&mut app, "Restore default");
        let calls = asked.borrow();
        let last = calls
            .iter()
            .rev()
            .find(|c| c["service"] == "application_shortcuts")
            .unwrap();
        assert_eq!(last["operation"], "forget");
        assert_eq!(last["id"], "close");
        assert_eq!(
            last["application"],
            super::super::desktop_shortcuts::CATEGORY
        );
        assert!(calls
            .iter()
            .filter(|c| c["service"] != "shutdown_shortcut")
            .all(|c| c["application"] == super::super::desktop_shortcuts::CATEGORY));
    }

    fn press_control(app: &mut App, label: &str) {
        let button = layout(app)
            .controls
            .into_iter()
            .find(|c| c.label == label)
            .unwrap_or_else(|| panic!("no {label} button"))
            .visible;
        click_rect(app, button);
    }

    fn desktop_answer(rows: serde_json::Value, reason: Option<&str>) -> Vec<u8> {
        serde_json::to_vec(
            &serde_json::json!({"version": 1, "rows": rows, "next": null,
            "application": null, "reason": reason, "revision": 1}),
        )
        .unwrap()
    }

    fn command_row() -> serde_json::Value {
        serde_json::json!({
            "application": super::super::desktop_shortcuts::CATEGORY, "id": "command-3",
            "application_label": "Custom command", "description": "Start work",
            "trigger": null, "kind": "command", "enabled": false, "revoked": false,
            "live": true, "problem": null, "command": "start-work --quiet", "terminal": true
        })
    }

    fn recording_desktop(
        rows: serde_json::Value,
        answer: impl Fn(&serde_json::Value) -> Option<String> + 'static,
    ) -> std::rc::Rc<std::cell::RefCell<Vec<serde_json::Value>>> {
        let asked = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let heard = asked.clone();
        crate::keyboard::service::stand_a_desktop_up(move |body| {
            let call: serde_json::Value = serde_json::from_slice(body).unwrap();
            heard.borrow_mut().push(call.clone());
            if call["service"] == "shutdown_shortcut" {
                return Ok(super::super::shutdown_shortcut::answer(Choice::Ask));
            }
            let operation = call["operation"].as_str().unwrap_or_default();
            if operation.ends_with("-command") {
                let reason = answer(&call);
                return Ok(desktop_answer(serde_json::json!([]), reason.as_deref()));
            }
            Ok(desktop_answer(rows.clone(), None))
        });
        asked
    }

    fn open_desktop_tab() -> App {
        let mut app = shortcut_app(View::DesktopShortcuts);
        app.resized(1000, 700);
        app.super_escape.refresh();
        app.shortcuts.refresh(true);
        assert!(app.shortcuts.desktop && app.shortcuts.open);
        app
    }

    #[test]
    fn adding_a_command_sends_what_was_typed_and_keeps_a_refusal_in_the_question() {
        use crate::keyboard::app::Key;
        use seeddesk_ui::TextFieldModifiers;
        let refusals = std::rc::Rc::new(std::cell::Cell::new(1));
        let left = refusals.clone();
        let asked = recording_desktop(serde_json::json!([command_row()]), move |_| {
            (left.get() > 0).then(|| {
                left.set(left.get() - 1);
                "Commands run without a shell. Put pipes and redirections in a script and run the script.".to_owned()
            })
        });
        let mut app = open_desktop_tab();
        press_control(&mut app, "Add command…");
        assert!(app.shortcuts.editor.is_some());
        let none = TextFieldModifiers::default();
        assert!(app.key(Key::Character, none, Some("Start work")));
        assert!(app.key(Key::Tab(false), none, None));
        assert!(app.key(Key::Character, none, Some("start-work | tee log")));
        assert!(
            app.shortcuts.query.is_empty(),
            "typing reaches the question, not the search"
        );
        let editor = app.shortcuts.editor.clone().unwrap();
        let tick = super::super::command_editor::layout(&app, &editor).terminal;
        let (x, y) = (f64::from(tick.x + 4), f64::from(tick.centre_y()));
        assert_eq!(app.target(x, y), Some(Target::CommandTerminal));
        app.press(x, y);
        app.release(x, y);
        assert!(app.shortcuts.editor.as_ref().unwrap().terminal);
        assert!(app.key(Key::Enter, none, None));
        let sent = asked
            .borrow()
            .iter()
            .rev()
            .find(|c| c["operation"] == "add-command")
            .cloned()
            .expect("an add-command request");
        assert_eq!(sent["service"], "application_shortcuts");
        assert_eq!(
            sent["application"],
            super::super::desktop_shortcuts::CATEGORY
        );
        assert_eq!(sent["name"], "Start work");
        assert_eq!(sent["command"], "start-work | tee log");
        assert_eq!(sent["terminal"], true);
        let editor = app
            .shortcuts
            .editor
            .as_ref()
            .expect("the question stays open");
        assert!(!editor.pending);
        assert!(editor
            .complaint
            .as_deref()
            .is_some_and(|c| c.contains("without a shell")));
        assert!(app.key(Key::Enter, none, None));
        assert!(app.shortcuts.editor.is_none());
        assert_eq!(refusals.get(), 0);
        assert!(app.shortcuts.rows.iter().any(|r| r.id == "command-3"));
        assert_eq!(
            asked
                .borrow()
                .iter()
                .rev()
                .find(|c| c["service"] == "application_shortcuts")
                .unwrap()["operation"],
            "query",
            "the list was read again after the command was added"
        );
    }

    #[test]
    fn command_rows_offer_edit_and_remove_and_remove_asks_the_desktop() {
        use crate::keyboard::app::Key;
        let asked = recording_desktop(serde_json::json!([command_row()]), |_| None);
        let mut app = open_desktop_tab();
        let row = app.shortcuts.rows[0].clone();
        assert_eq!(row.command, "start-work --quiet");
        assert_eq!(
            entries(&app),
            ["# My commands 1", "command-3"],
            "a saved command stands first, under its own heading"
        );
        app.shortcuts.select(Some(0));
        let labels = layout(&app)
            .controls
            .into_iter()
            .filter(|c| matches!(c.target, Target::ShortcutAction(0, _)))
            .map(|c| c.label)
            .collect::<Vec<_>>();
        assert_eq!(labels, ["Change…", "Edit…", "Enable", "Remove"]);
        press_control(&mut app, "Edit…");
        let editor = app.shortcuts.editor.as_ref().expect("an edit question");
        assert_eq!(editor.id.as_deref(), Some("command-3"));
        assert_eq!(editor.name.text(), "Start work");
        assert_eq!(editor.command.text(), "start-work --quiet");
        assert!(editor.terminal);
        assert!(app.key(
            Key::Escape,
            seeddesk_ui::TextFieldModifiers::default(),
            None
        ));
        assert!(app.shortcuts.editor.is_none());
        assert!(!asked
            .borrow()
            .iter()
            .any(|c| c["operation"] == "edit-command"));
        press_control(&mut app, "Remove");
        let sent = asked
            .borrow()
            .iter()
            .rev()
            .find(|c| c["service"] == "application_shortcuts" && c["operation"] != "query")
            .cloned()
            .unwrap();
        assert_eq!(sent["operation"], "remove-command");
        assert_eq!(sent["id"], "command-3");
        assert_eq!(
            sent["application"],
            super::super::desktop_shortcuts::CATEGORY
        );
    }

    #[test]
    fn a_desktop_without_custom_commands_says_so_in_the_question() {
        use crate::keyboard::app::Key;
        let _asked = recording_desktop(serde_json::json!([]), |_| {
            Some("Settings sent an unknown shortcut action.".to_owned())
        });
        let mut app = open_desktop_tab();
        press_control(&mut app, "Add command…");
        let none = seeddesk_ui::TextFieldModifiers::default();
        app.key(Key::Character, none, Some("Backup"));
        assert!(app.key(Key::Enter, none, None));
        assert_eq!(
            app.shortcuts
                .editor
                .as_ref()
                .and_then(|e| e.complaint.as_deref()),
            Some("Settings sent an unknown shortcut action.")
        );
        let filter = layout(&app)
            .controls
            .into_iter()
            .find(|c| matches!(c.target, Target::ShortcutFilter(_)))
            .unwrap()
            .visible;
        assert_eq!(
            app.target(f64::from(filter.centre_x()), f64::from(filter.centre_y())),
            None
        );
    }

    fn shown_lines(app: &App) -> Vec<seeddesk_ui::shown_text::ShownLine> {
        let size = (app.width, app.height);
        seeddesk_app_drawing::shown_text::recording(Vec::new(), (1, size), || {
            seeddesk_settings_ui::test_support::Frame::render(size.0, size.1, 1, |canvas| {
                crate::keyboard::paint::frame(canvas, app);
            })
            .keep(seeddesk_app_media::frame_png::keep);
        })
        .1
        .lines()
        .to_vec()
    }
    fn whole(line: &seeddesk_ui::shown_text::ShownLine) -> &str {
        line.whole.as_deref().unwrap_or(&line.text)
    }

    #[test]
    fn a_name_too_long_for_its_row_is_shown_shortened_and_copied_whole() {
        let mut app = desktop_tab();
        let long = "Open the yearly accounts of every department ".repeat(6);
        let long = long.trim_end();
        app.shortcuts.rows[0].description = long.to_owned();
        let id = app.shortcuts.rows[0].id.clone();
        app.shortcuts.select(Some(0));
        app.shortcuts.rows.retain(|row| row.id == id);
        let lines = shown_lines(&app);
        let names: Vec<_> = lines.iter().filter(|line| whole(line) == long).collect();
        assert_eq!(names.len(), 2, "in the list and in the detail below it");
        for line in names {
            assert_ne!(&*line.text, long, "shortened to fit");
        }
    }

    #[test]
    fn a_long_refusal_wraps_below_the_chosen_row_and_moves_no_button() {
        let mut app = desktop_tab();
        app.shortcuts.select(Some(0));
        let before = layout(&app);
        let refusal = "The desktop could not save this key because another application holds it. Close that application, or choose other keys for this action, and then try again.";
        app.shortcuts.reason = Some(Failure::External(refusal.into()));
        let after = layout(&app);
        assert_eq!(before.detail_text, after.detail_text);
        let places = |l: &Layout| l.controls.iter().map(|c| c.rectangle).collect::<Vec<_>>();
        assert_eq!(places(&before), places(&after));
        let spoken = |app: &App| -> Vec<String> {
            let area = layout(app).detail_text;
            shown_lines(app)
                .iter()
                .filter(|line| {
                    let y = line.baseline as i32;
                    y > area.y && y <= area.bottom() && line.left as i32 >= area.x
                })
                .map(|line| whole(line).to_owned())
                .collect()
        };
        let said = spoken(&app);
        assert!((2..=3).contains(&said.len()), "{said:?}");
        assert_eq!(said.join(" "), refusal);

        // Longer than the lines kept for it: the last one carries the rest.
        let endless = refusal.repeat(6);
        app.shortcuts.reason = Some(Failure::External(endless.clone()));
        let said = spoken(&app);
        assert_eq!(said.len(), 3);
        assert_eq!(said.join(" "), endless);
    }

    #[test]
    fn a_low_window_keeps_its_rows_rather_than_the_lines_below_them() {
        let mut app = desktop_tab();
        app.resized(760, 330);
        let l = layout(&app);
        assert_eq!(l.detail_text.height, detail_line());
        assert!(l.detail.bottom() <= 330);
    }

    #[test]
    fn a_shortcut_tab_never_opens_the_character_search_behind_its_list() {
        for view in [View::DesktopShortcuts, View::AppShortcuts] {
            let mut app = shortcut_app(view);
            let name = t("Find a character");
            let table = app.command_table();
            let find = seeddesk_settings_ui::test_support::command_by_name(&table, name);
            assert!(!find.enabled);
            assert!(!app.run_table_command(find.action));
            assert!(!app.characters.is_open());
            let typed = app.key(
                super::super::app::Key::Character,
                seeddesk_settings_ui::test_support::PLAIN,
                Some("x"),
            );
            assert!(typed);
            assert_eq!(app.shortcuts.query.text(), "x", "keys stay with the list");
        }
        let app = crate::keyboard::fixture::app();
        let table = app.command_table();
        assert!(
            seeddesk_settings_ui::test_support::command_by_name(&table, t("Find a character"))
                .enabled,
            "the Layouts tab offers it"
        );
    }

    /// A keymap handed to a shortcut tab is neither compiled nor followed by
    /// a question to the desktop; the Layouts tab does both.
    #[test]
    fn only_the_layouts_tab_follows_the_keymap() {
        use crate::page::Page as _;
        let asked = std::rc::Rc::new(std::cell::Cell::new(0));
        let count = asked.clone();
        let keymap = crate::keyboard::fixture::keymap("de,us");
        let mut tab = crate::keyboard::KeyboardPage::from_test_app(desktop_tab());
        crate::keyboard::service::stand_a_desktop_up(move |_| {
            count.set(count.get() + 1);
            Err("no desktop".into())
        });
        assert!(!tab.keymap(&keymap));
        assert!(!tab.layout_group(1));
        tab.test_app().poll();
        assert_eq!(asked.get(), 0);
        assert!(tab.test_app().live.groups.is_empty());

        let mut layouts =
            crate::keyboard::KeyboardPage::from_test_app(crate::keyboard::fixture::app());
        assert!(layouts.keymap(&keymap));
        assert_eq!(layouts.test_app().live.groups.len(), 2);
    }

    #[test]
    fn a_hidden_application_tab_asks_nothing_and_reads_at_once_when_shown() {
        let now = Instant::now();
        let mut page = Page {
            open: true,
            rows: vec![Row::default()],
            ..Page::default()
        };
        page.poll_status_with(now, || panic!("not due yet"));
        page.shown(false, now);
        let later = now + Duration::from_secs(60);
        assert_eq!(page.status_wait(later), None, "no timer wakes the window");
        assert!(!page.poll_status_with(later, || panic!("nobody sees the answer")));

        page.shown(true, later);
        assert_eq!(page.status_wait(later), Some(Duration::ZERO));
        let (_send, receive) = mpsc::sync_channel(1);
        page.poll_status_with(later, || receive);
        assert!(page.status_work.is_busy());

        // Told twice that it is shown, it keeps its pace.
        let mut steady = Page {
            open: true,
            ..Page::default()
        };
        steady.poll_status_with(now, || panic!("not due yet"));
        steady.shown(true, now);
        assert_eq!(steady.status_wait(now), Some(STATUS_INTERVAL));
    }
}
