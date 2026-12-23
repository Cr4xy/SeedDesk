use crate::page::{Page, Preclose};
use crate::pages::printers::{
    drafts::{CloseState, Keeper, Kept, QueueDraft, Setup},
    service::{self, Answer, Task},
    view,
    widget::WidgetSource,
};
use crate::service_locale::{self as loc, DeferredText};
use seeddesk_app_drawing::widget_source;
use seeddesk_app_drawing::{canvas::Canvas, text::Text};
use seeddesk_app_storage::owned_work::{AdmissionError, Completion, OwnedWorkSlot, WorkerReply};
use seeddesk_app_ui::{inventory::WorkSnapshot, ButtonState};
use seeddesk_app_widgets::{
    field::Field,
    field_input::{Input, PasteFailure},
    keys,
    number_field::{self, NumberField, Part},
    scroll_view::Wheel,
};
use seeddesk_control_ui::key_of;
use seeddesk_printing::{Device, Job, Options, Printer, Snapshot, StateBase, StatePresentation};
use seeddesk_ui::{stable_list::StableList, TextFieldModifiers};
use smithay_client_toolkit::seat::keyboard::{KeyEvent, Keysym, Modifiers};
use smithay_client_toolkit::seat::pointer::{PointerEventKind, BTN_LEFT};
use std::{
    any::Any,
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    sync::{mpsc::Receiver, Arc},
    time::{Duration, Instant},
};

pub const ACTION: WidgetSource = widget_source!(Action);

fn d(key: &'static str) -> DeferredText {
    loc::deferred(key, &[])
}

fn unavailable_presentation() -> StatePresentation {
    StatePresentation {
        base: StateBase::Unavailable,
        reason: None,
    }
}

fn find_job<'a>(jobs: &'a [Job], destination: &str, id: u32) -> Option<&'a Job> {
    jobs.iter()
        .find(|j| j.id == id && j.destination == destination)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PasteTarget {
    target: Target,
    field: Field,
}
pub use seeddesk_control_ui::form::Key;
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Target {
    Printers,
    Jobs,
    AddTab,
    Refresh,
    Discover,
    Select(String),
    Address(String),
    Cancel(String, u32),
    Hold(String, u32),
    Release(String, u32),
    JobInfo(String, u32),
    Name,
    Manual,
    Add,
    Media,
    Sides,
    Color,
    /// How many copies: the shared number field, which holds the keys once
    /// pressed, as the queue name and the address do on the Add printer tab.
    Copies,
    Save,
    Default,
    TestPage,
    Remove,
    ConfirmRemove,
    KeepPrinter,
    /// From a printer's own page to the list it was chosen from.
    Back,
    Previous,
    Next,
    /// Let go of the unsaved choices kept for queues this computer no longer
    /// lists.
    ForgetMissing,
}
impl Target {
    /// The header controls: the three tabs and Refresh. They keep their place
    /// and their meaning through every redraw, which is why `enabled` never
    /// settles them and why a settle never takes a press aimed at one.
    fn keeps_its_place(&self) -> bool {
        matches!(
            self,
            Self::Printers | Self::Jobs | Self::AddTab | Self::Refresh
        )
    }

    pub(super) fn tab(&self) -> Option<Tab> {
        match self {
            Self::Printers => Some(Tab::Printers),
            Self::Jobs => Some(Tab::Jobs),
            Self::AddTab => Some(Tab::Add),
            _ => None,
        }
    }

    pub(super) fn static_control_id(&self) -> Option<&'static str> {
        Some(match self {
            Self::Printers => "printer-tab-printers",
            Self::Jobs => "printer-tab-jobs",
            Self::AddTab => "printer-tab-add",
            Self::Refresh => "printer-refresh",
            Self::Discover => "printer-discover",
            Self::Add => "printer-add",
            Self::Default => "printer-default",
            Self::Save => "printer-save",
            Self::TestPage => "printer-test-page",
            Self::Remove => "printer-remove",
            Self::ConfirmRemove => "printer-confirm-remove",
            Self::KeepPrinter => "printer-keep",
            Self::Back => "printer-back",
            Self::ForgetMissing => "printer-forget-missing",
            _ => return None,
        })
    }

    fn job_target(&self) -> Option<(&str, u32)> {
        match self {
            Self::Cancel(d, id)
            | Self::JobInfo(d, id)
            | Self::Hold(d, id)
            | Self::Release(d, id) => Some((d.as_str(), *id)),
            _ => None,
        }
    }

    fn job_allowed(&self, job: &Job) -> bool {
        match self {
            Self::Cancel(..) => job.active,
            Self::Hold(..) => job.can_hold(),
            Self::Release(..) => job.can_release(),
            _ => true,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Printers,
    Jobs,
    Add,
}
fn copies_field(copies: u32, printer: &Printer) -> NumberField {
    NumberField::whole(i64::from(copies), 1, i64::from(printer.max_copies.max(1)))
}
fn state_text(raw: &str, presentation: Option<&StatePresentation>) -> DeferredText {
    presentation.map_or_else(
        || raw.to_owned().into(),
        |state| seeddesk_app_documents::printing::state_message(state).into(),
    )
}
fn job_message(job: &Job) -> DeferredText {
    loc::composed(
        "Job {value}: {value2}",
        &[
            ("value", job.id.to_string().into()),
            (
                "value2",
                state_text(&job.state, job.state_presentation.as_ref()),
            ),
        ],
    )
}
fn printer_message(printer: &Printer) -> DeferredText {
    let state = state_text(&printer.state, printer.state_presentation.as_ref());
    if printer.accepting {
        state
    } else {
        loc::composed("{value}. This queue is not accepting new jobs. Ask its administrator to enable submissions.", &[("value", state)])
    }
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum ObservedControlKey {
    Queue(String),
    Job(String, u32),
}

#[derive(Default)]
struct ControlIdentities {
    next: u64,
    current: BTreeMap<ObservedControlKey, u64>,
}

impl ControlIdentities {
    fn accept(&mut self, snapshot: &Snapshot) {
        // Only an accepted model result allocates or retires these identities.
        // We cannot detect a backend replacement absent an observed removal.
        if snapshot.printers.len() > seeddesk_printing::MAX_PRINTERS {
            self.current.clear();
            return;
        }
        let mut counts = BTreeMap::new();
        for printer in &snapshot.printers {
            if seeddesk_printing::valid_name(&printer.name) {
                *counts
                    .entry(ObservedControlKey::Queue(printer.name.clone()))
                    .or_insert(0_usize) += 1;
            }
        }
        for job in &snapshot.jobs {
            if seeddesk_printing::valid_name(&job.destination)
                && job.id > 0
                && job.id <= i32::MAX as u32
            {
                *counts
                    .entry(ObservedControlKey::Job(job.destination.clone(), job.id))
                    .or_insert(0_usize) += 1;
            }
        }
        self.current.retain(|key, _| counts.get(key) == Some(&1));
        for (key, count) in counts {
            if count != 1 || self.current.contains_key(&key) {
                continue;
            }
            let Some(identity) = self.next.checked_add(1) else {
                continue;
            };
            self.next = identity;
            self.current.insert(key, identity);
        }
    }

    fn for_target(&self, target: &Target) -> Option<String> {
        let (key, prefix) = match target {
            Target::Select(name) => (ObservedControlKey::Queue(name.clone()), "printer-queue"),
            Target::JobInfo(destination, id) => (
                ObservedControlKey::Job(destination.clone(), *id),
                "printer-job",
            ),
            Target::Cancel(destination, id) => (
                ObservedControlKey::Job(destination.clone(), *id),
                "printer-cancel",
            ),
            Target::Hold(destination, id) => (
                ObservedControlKey::Job(destination.clone(), *id),
                "printer-hold",
            ),
            Target::Release(destination, id) => (
                ObservedControlKey::Job(destination.clone(), *id),
                "printer-release",
            ),
            _ => return None,
        };
        self.current
            .get(&key)
            .map(|identity| format!("{prefix}-{identity}"))
    }
}

#[derive(Default)]
enum WorkKind {
    #[default]
    Other,
    Selection {
        name: String,
        navigation: u64,
    },
    Preferences {
        default: bool,
        name: String,
        identity: Option<seeddesk_printing::QueueIdentity>,
        sent: Options,
    },
    Add {
        name: String,
        address: String,
    },
}

pub struct App {
    client: seeddesk_printing::Client,
    pub text: Text,
    pub width: i32,
    pub height: i32,
    pub snapshot: Snapshot,
    pub selected: Option<Printer>,
    pub removing: Option<String>,
    removing_printer: Option<Printer>,
    selected_job: Option<(String, u32)>,
    pub options: Options,
    pub discovered: Vec<Device>,
    pub name: Field,
    pub address: Field,
    /// The queue name last proposed for a discovered printer: while the field
    /// still says it, another printer may propose its own.
    suggested_name: String,
    pub copies: NumberField,
    pub copies_hovered: Option<Part>,
    pub copies_pressed: Option<Part>,
    /// The field that holds the keys: the queue name or the address on the
    /// Add printer tab, or the copies of the selected printer.
    pub field: Target,
    pub tab: Tab,
    pub page: usize,
    pub message: DeferredText,
    pub failed: bool,
    pub hover: Option<Target>,
    pub pressed: Option<Target>,
    work: OwnedWorkSlot<Result<Answer, DeferredText>>,
    clear_snapshot_on_error: bool,
    work_kind: WorkKind,
    navigation: u64,
    stable: StableList<Arc<Snapshot>>,
    latest: Option<Arc<Snapshot>>,
    read_failed: bool,
    missing_queues: BTreeSet<String>,
    missing_jobs: BTreeSet<(String, u32)>,
    pressed_identity: Option<String>,
    pointer: Option<(f64, f64)>,
    preference_failure: Option<DeferredText>,
    read_failure_since: Option<i64>,
    zone: seeddesk_app_services::localtime::TimeZone,
    control_identities: ControlIdentities,
    command_ids: RefCell<seeddesk_app_widgets::commands::Identities<(Target, Option<String>)>>,
    stable_at: Instant,
    next_refresh: Instant,
    /// Another page is shown instead: nothing is read again meanwhile.
    hidden: bool,
    /// Unsaved choices of every queue but the selected one, whose choices are
    /// in the editors above until another takes its place.
    drafts: BTreeMap<String, QueueDraft>,
    /// The copy of the unsaved choices kept for the next window.
    keeper: Keeper,
}
impl App {
    pub fn new(text: Text) -> Self {
        let mut app = Self::empty(text);
        app.keeper = Keeper::of_settings();
        app.keeper.look();
        app.begin(Task::InitialRead, d("Reading printers and your jobs…"));
        app
    }
    pub fn empty(text: Text) -> Self {
        Self {
            client: seeddesk_printing::Client::local(),
            text,
            width: 900,
            height: 680,
            snapshot: Snapshot::default(),
            selected: None,
            removing: None,
            removing_printer: None,
            selected_job: None,
            options: Options::default(),
            discovered: vec![],
            name: Field::new(""),
            address: Field::new(""),
            suggested_name: String::new(),
            copies: NumberField::whole(1, 1, 1),
            copies_hovered: None,
            copies_pressed: None,
            field: Target::Manual,
            tab: Tab::Printers,
            page: 0,
            message: Default::default(),
            failed: false,
            hover: None,
            pressed: None,
            work: OwnedWorkSlot::default(),
            clear_snapshot_on_error: false,
            work_kind: WorkKind::Other,
            navigation: 0,
            stable: StableList::default(),
            latest: None,
            read_failed: false,
            missing_queues: BTreeSet::new(),
            missing_jobs: BTreeSet::new(),
            pressed_identity: None,
            pointer: None,
            preference_failure: None,
            read_failure_since: None,
            zone: seeddesk_app_services::localtime::TimeZone::utc(),
            control_identities: ControlIdentities::default(),
            command_ids: RefCell::new(Default::default()),
            stable_at: Instant::now(),
            next_refresh: Instant::now() + Duration::from_secs(5),
            hidden: false,
            drafts: BTreeMap::new(),
            keeper: Keeper::in_directory(None),
        }
    }
    fn begin(&mut self, task: Task, message: impl Into<DeferredText>) {
        self.begin_using(task, message, service::start);
    }
    fn begin_using(
        &mut self,
        task: Task,
        message: impl Into<DeferredText>,
        start: impl FnOnce(Task, seeddesk_printing::Client) -> Receiver<Result<Answer, DeferredText>>,
    ) {
        let clear_snapshot_on_error = matches!(task, Task::Refresh | Task::InitialRead);
        let work_kind = match &task {
            Task::Select(name) => WorkKind::Selection {
                name: name.clone(),
                navigation: self.navigation,
            },
            Task::Preferences {
                default,
                printer,
                options,
            } => WorkKind::Preferences {
                default: *default,
                name: printer.name.clone(),
                identity: printer.identity.clone(),
                sent: options.clone(),
            },
            Task::Add { name, address } => WorkKind::Add {
                name: name.clone(),
                address: address.clone(),
            },
            _ => WorkKind::Other,
        };
        let client = self.client.clone();
        match self.work.start_foreground(|| start(task, client)) {
            Ok(()) => {}
            Err(AdmissionError::Busy) => return,
            Err(AdmissionError::IdentityExhausted) => panic!("printer work identity exhausted"),
        }
        self.clear_snapshot_on_error = clear_snapshot_on_error;
        self.work_kind = work_kind;
        self.pressed = None;
        self.message = message.into();
        self.failed = false;
    }
    /// Re-read printers and jobs on a 5-second timer.
    /// Leaves the status line, held presses, and control pressability untouched while in flight.
    fn begin_background_refresh(&mut self) {
        self.begin_background_using(service::start);
    }
    fn begin_background_using(
        &mut self,
        start: impl FnOnce(Task, seeddesk_printing::Client) -> Receiver<Result<Answer, DeferredText>>,
    ) {
        let client = self.client.clone();
        if self
            .work
            .start_observation(|| start(Task::Refresh, client))
            .is_ok()
        {
            self.clear_snapshot_on_error = false;
            self.work_kind = WorkKind::Other;
        }
    }
    pub fn busy(&self) -> bool {
        self.work.is_busy()
    }
    /// The page is shown or put behind another. Shown again, it reads the
    /// printers at once; what changed meanwhile went unseen.
    pub fn shown(&mut self, shown: bool) {
        if shown && self.hidden {
            self.next_refresh = Instant::now();
        }
        self.hidden = !shown;
    }
    /// Whether the printers are read again by the clock just now.
    fn follows_printers(&self) -> bool {
        !self.hidden && !self.busy() && self.pressed.is_none() && self.tab != Tab::Add
    }
    /// The last foreground request stays visible through background refreshes.
    /// Neither a timer read nor its answer can impersonate a user's new work.
    pub fn foreground_work(&self) -> Option<&WorkSnapshot> {
        self.work.foreground_work()
    }
    #[cfg(test)]
    pub(crate) fn hold_work_for_test(
        &mut self,
    ) -> std::sync::mpsc::Sender<Result<Answer, DeferredText>> {
        let (send, receive) = std::sync::mpsc::channel();
        self.begin_using(Task::Discover, d("Discovering"), |_, _| receive);
        send
    }
    pub fn control_identity(&self, target: &Target) -> Option<String> {
        // Identity records an observed occurrence. A failed read revokes
        // its action through enabled/target_available, without observing
        // that the occurrence was removed.
        self.control_identities.for_target(target)
    }
    /// Debounce presses for 500ms after layout changes, sparing fixed-position header controls so
    /// background refreshes do not drop held clicks.
    fn settle_controls(&mut self) {
        self.stable_at = Instant::now() + Duration::from_millis(500);
        if !self.pressed.as_ref().is_some_and(Target::keeps_its_place) {
            self.pressed = None;
        }
    }
    fn authority(&self) -> &Snapshot {
        self.latest.as_deref().unwrap_or(&self.snapshot)
    }
    fn queue_available(&self, name: &str) -> bool {
        !self.read_failed
            && !self.missing_queues.contains(name)
            && (self.latest.is_none() || self.authority().printers.iter().any(|p| p.name == name))
    }
    fn target_available(&self, target: &Target) -> bool {
        if let Some((destination, id)) = target.job_target() {
            return !self.read_failed
                && !self.missing_jobs.contains(&(destination.to_owned(), id))
                && find_job(&self.authority().jobs, destination, id)
                    .is_some_and(|job| target.job_allowed(job));
        }
        match target {
            Target::Select(name) => self.queue_available(name),
            Target::Media
            | Target::Sides
            | Target::Color
            | Target::Copies
            | Target::Save
            | Target::Default
            | Target::TestPage
            | Target::Remove
            | Target::ConfirmRemove => self
                .selected
                .as_ref()
                .is_some_and(|p| self.queue_available(&p.name)),
            _ => true,
        }
    }
    fn adopt_structure(&mut self, snapshot: Arc<Snapshot>) {
        self.snapshot = (*snapshot).clone();
        self.missing_queues.clear();
        self.missing_jobs.clear();
        self.page = self.page.min(self.last_page());
        if let Some(selected) = &mut self.selected {
            if let Some(current) = self
                .snapshot
                .printers
                .iter()
                .find(|p| p.name == selected.name)
            {
                selected.state = current.state.clone();
                selected.state_presentation = current.state_presentation;
                selected.accepting = current.accepting;
            }
        }
        if self.selected.as_ref().is_some_and(|selected| {
            !self
                .snapshot
                .printers
                .iter()
                .any(|p| p.name == selected.name)
        }) {
            self.stash_selected();
            self.selected = None;
            self.navigation = self.navigation.wrapping_add(1);
            self.removing = None;
        }
    }
    fn update_values(&mut self, latest: &Snapshot) {
        self.snapshot.default = latest.default.clone();
        for printer in &mut self.snapshot.printers {
            if let Some(current) = latest
                .printers
                .iter()
                .find(|p| p.name == printer.name)
                .filter(|_| !self.missing_queues.contains(&printer.name))
            {
                printer.state.clone_from(&current.state);
                printer.accepting = current.accepting;
            } else {
                self.missing_queues.insert(printer.name.clone());
                printer.state = loc::text("Unavailable").into();
                printer.accepting = false;
            }
        }
        for job in &mut self.snapshot.jobs {
            if let Some(current) = find_job(&latest.jobs, &job.destination, job.id).filter(|_| {
                !self
                    .missing_jobs
                    .contains(&(job.destination.clone(), job.id))
            }) {
                job.state.clone_from(&current.state);
                job.state_presentation = current.state_presentation;
                job.completed_sheets = current.completed_sheets;
                job.total_sheets = current.total_sheets;
                job.active = current.active;
            } else {
                self.missing_jobs.insert((job.destination.clone(), job.id));
                job.state = "Unavailable".into();
                job.state_presentation = Some(unavailable_presentation());
                job.active = false;
            }
        }
        if let Some(selected) = &mut self.selected {
            if let Some(current) = latest
                .printers
                .iter()
                .find(|p| p.name == selected.name)
                .filter(|_| !self.missing_queues.contains(&selected.name))
            {
                selected.state.clone_from(&current.state);
                selected.state_presentation = current.state_presentation;
                selected.accepting = current.accepting;
            } else {
                self.missing_queues.insert(selected.name.clone());
                selected.state = "Unavailable".into();
                selected.state_presentation = Some(unavailable_presentation());
                selected.accepting = false;
            }
        }
    }
    fn offer_snapshot(&mut self, snapshot: Snapshot, background: bool) {
        self.control_identities.accept(&snapshot);
        self.read_failed = false;
        self.read_failure_since = None;
        self.update_values(&snapshot);
        let latest = Arc::new(snapshot);
        self.latest = Some(latest.clone());
        if background {
            if let Some(snapshot) = self.stable.offer(latest) {
                self.adopt_structure(snapshot);
            }
        } else {
            self.stable.discard_pending();
            self.adopt_structure(latest);
        }
    }
    fn explicit_structure(&mut self) {
        self.stable.discard_pending();
        if !self.read_failed {
            if let Some(snapshot) = self.latest.clone() {
                self.adopt_structure(snapshot);
            }
        }
    }
    fn protect_pointer(&mut self) -> bool {
        let header_bottom = view::compute(self)
            .controls
            .iter()
            .filter(|c| c.target.as_ref().is_some_and(Target::keeps_its_place))
            .map(|c| c.area.bottom())
            .max()
            .unwrap_or(0);
        let over = self.pointer.is_some_and(|(x, y)| {
            x >= 0.0
                && x < f64::from(self.width)
                && y >= f64::from(header_bottom)
                && y < f64::from(self.height)
        });
        if let Some(snapshot) = self.stable.pointer(over) {
            self.adopt_structure(snapshot);
            true
        } else {
            false
        }
    }
    fn snapshot_message(&self) -> DeferredText {
        if let Some((destination, id)) = &self.selected_job {
            find_job(&self.snapshot.jobs, destination, *id).map_or_else(
                || d("That job is no longer available. Select another job."),
                job_message,
            )
        } else if let Some(printer) = &self.selected {
            printer_message(printer)
        } else if let Some((notice, _)) = self.keeper.notice() {
            notice
        } else if let Some(names) = self.missing_drafts().filter(|_| self.tab == Tab::Printers) {
            loc::composed(
                "Unsaved choices are kept for printers this computer no longer lists: {names}. They come back if the printer does; press {forget} to let them go.",
                &[
                    ("names", names.join(", ").into()),
                    ("forget", d("Forget changes for missing printers")),
                ],
            )
        } else if self.snapshot.printers.is_empty() {
            d("No configured printers. Open Add printer to discover or enter an address.")
        } else {
            d("Status from CUPS. Jobs shown belong to your account.")
        }
    }
    pub fn poll(&mut self) -> bool {
        let mut changed = self.poll_keeper();
        if let Some(received) = self.work.try_receive() {
            let background = received.token.is_observation();
            let result = match received.reply {
                WorkerReply::Answer(Ok(Answer::InitialRead { zone, snapshot })) => {
                    self.zone = zone;
                    snapshot.map(Answer::Snapshot)
                }
                WorkerReply::Answer(result) => result,
                WorkerReply::Disconnected
                    if matches!(&self.work_kind, WorkKind::Preferences { .. }) =>
                {
                    Err(d(service::UNCONFIRMED_PREFERENCES))
                }
                WorkerReply::Disconnected => Err(d(
                    "The printing operation ended without a result. Refresh to check its state.",
                )),
            };
            let kind = std::mem::take(&mut self.work_kind);
            let obsolete = match &kind {
                WorkKind::Selection { name, navigation } => {
                    self.tab != Tab::Printers
                        || *navigation != self.navigation
                        || matches!(&result, Ok(Answer::Printer(printer)) if printer.name != *name)
                }
                _ => false,
            };
            let completion = if result.is_ok() {
                Completion::Succeeded
            } else {
                Completion::Failed
            };
            if obsolete {
                self.work
                    .accept(&received.token, completion)
                    .expect("the worker owns its result");
                return true;
            }
            if !background {
                self.settle_controls();
            }
            changed = true;
            match result {
                Ok(Answer::InitialRead { .. }) => unreachable!("initial read was normalized above"),
                Ok(Answer::Snapshot(snapshot)) => {
                    self.offer_snapshot(snapshot, background);
                    if self.preference_failure.is_none() {
                        self.show_snapshot_message();
                    }
                }
                Ok(Answer::Printer(printer)) => {
                    self.message = printer_message(&printer);
                    self.failed = false;
                    self.show_printer(printer);
                }
                Ok(Answer::Discovery(found)) => {
                    self.discovered = found;
                    self.page = 0;
                    self.message = d(if self.discovered.is_empty() {
                        "No printers were found. Check that the printer is switched on and on this network, or enter an ipp:// or ipps:// address."
                    } else {
                        "Searching changes no printer configuration. Select a printer, name the queue, then Add system printer."
                    });
                }
                Ok(Answer::Removed(name)) => {
                    let mut snapshot = self.authority().clone();
                    snapshot.printers.retain(|p| p.name != name);
                    snapshot.jobs.retain(|j| j.destination != name);
                    if snapshot.default.as_ref() == Some(&name) {
                        snapshot.default = None;
                    }
                    self.drafts.remove(&name);
                    self.offer_snapshot(snapshot, false);
                    self.selected = None;
                    self.removing = None;
                    self.navigation = self.navigation.wrapping_add(1);
                    self.message = loc::deferred(
                        "Printer {name} was removed from the system.",
                        &[("name", &name)],
                    );
                }
                Ok(Answer::TestPage(id)) => {
                    self.message = loc::deferred(
                        "Test page accepted as job {id}. Check Your jobs for progress; acceptance does not mean it has printed yet.",
                        &[("id", &id.to_string())],
                    );
                }
                Ok(Answer::JobChanged(job)) => {
                    self.message = job_message(&job);
                    self.failed = false;
                    let mut snapshot = self.authority().clone();
                    if let Some(current) = snapshot
                        .jobs
                        .iter_mut()
                        .find(|j| j.id == job.id && j.destination == job.destination)
                    {
                        *current = job;
                    } else {
                        snapshot.jobs.push(job);
                    }
                    self.offer_snapshot(snapshot, false);
                }
                Ok(Answer::Changed(message)) => {
                    match &kind {
                        // The printer stays open: what was saved is what it
                        // shows.
                        WorkKind::Preferences {
                            name,
                            identity,
                            sent,
                            default,
                        } => {
                            self.preferences_saved(name, identity.as_ref(), sent);
                            if *default {
                                self.default_saved(name);
                            }
                        }
                        WorkKind::Add { name, address } => {
                            // The setup became a printer: what was typed is
                            // no longer unsaved, unless it changed since.
                            if self.name.text() == name && self.address.text() == address {
                                self.name.set("");
                                self.address.set("");
                            }
                            self.leave_selected();
                        }
                        _ => self.leave_selected(),
                    }
                    self.message = message;
                }
                Err(reason) => {
                    self.removing = None;
                    self.failed = true;
                    if background || self.clear_snapshot_on_error {
                        self.stable.discard_pending();
                        self.read_failed = true;
                        if self.clear_snapshot_on_error {
                            self.snapshot = Snapshot::default();
                        }
                    }
                    if let WorkKind::Preferences {
                        default,
                        name,
                        identity,
                        sent,
                    } = kind
                    {
                        let retry = d(if default {
                            "Use as my default printer"
                        } else {
                            "Save my preferences"
                        });
                        let message = if reason == d(service::UNCONFIRMED_PREFERENCES) {
                            reason
                        } else {
                            loc::composed(
                                "Your print preferences were not saved. {reason} They are still shown here; press {retry} to try again.",
                                &[
                                    ("reason", reason.with_context("The printing operation failed.")),
                                    ("retry", retry),
                                ],
                            )
                        };
                        self.preferences_failed(name, identity, sent, message.clone());
                        self.message = message;
                    } else if let Some(message) = &self.preference_failure {
                        self.message = message.clone();
                    } else if background {
                        let since = *self
                            .read_failure_since
                            .get_or_insert_with(seeddesk_app_services::localtime::now);
                        let time = seeddesk_app_services::localtime::format(since, &self.zone);
                        self.message = loc::composed(
                            "Could not read the printers since {time}: {reason}",
                            &[
                                ("time", time.into()),
                                (
                                    "reason",
                                    reason.with_context("The printers could not be read."),
                                ),
                            ],
                        );
                    } else {
                        self.message = reason;
                    }
                }
            }
            self.message.refresh();
            if let Some(message) = &mut self.preference_failure {
                message.refresh();
            }
            if self.selected.is_none() && self.field == Target::Copies {
                self.field = Target::Manual;
            }
            self.work
                .accept(&received.token, completion)
                .expect("the accepted model result belongs to its admitted worker");
            self.next_refresh = Instant::now() + Duration::from_secs(5);
        }
        if self.follows_printers() && Instant::now() >= self.next_refresh {
            self.next_refresh = Instant::now() + Duration::from_secs(5);
            self.begin_background_refresh();
        }
        if Instant::now() >= self.stable_at && self.stable_at.elapsed() < Duration::from_millis(100)
        {
            changed = true;
        }
        changed
    }
    pub fn next_deadline(&self) -> Option<Instant> {
        let refresh = self.follows_printers().then_some(self.next_refresh);
        let settle = (Instant::now() < self.stable_at).then_some(self.stable_at);
        match (refresh, settle) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }
    pub fn enabled(&self, target: &Target) -> bool {
        if matches!(target, Target::Printers | Target::Jobs | Target::AddTab) {
            return true;
        }
        // A printer's page may be left while one of its changes is under
        // way, as it may by a tab.
        if *target == Target::Back {
            return self.selected.is_some()
                && self.removing.is_none()
                && Instant::now() >= self.stable_at;
        }
        if self.busy() && !self.work.is_observation() {
            return false;
        }
        // Refresh keeps its place and its meaning through every redraw, so a
        // press aimed at it was never aimed at something that has since
        // moved. The settle below protects the controls a snapshot can move.
        if matches!(target, Target::Refresh) {
            return true;
        }
        if Instant::now() < self.stable_at {
            return false;
        }
        if !self.target_available(target) {
            return false;
        }
        if self.removing.is_some() {
            return matches!(target, Target::ConfirmRemove | Target::KeepPrinter);
        }
        match target {
            Target::Remove => self.tab == Tab::Printers && self.selected.is_some(),
            Target::ConfirmRemove | Target::KeepPrinter => false,
            Target::TestPage => {
                self.tab == Tab::Printers
                    && self
                        .selected
                        .as_ref()
                        .is_some_and(|p| service::test_page_options(p, &self.options).is_some())
            }
            Target::Media => self.selected.as_ref().is_some_and(|p| p.media.len() > 1),
            Target::Sides => self.selected.as_ref().is_some_and(|p| p.sides.len() > 1),
            Target::Color => self.selected.as_ref().is_some_and(|p| p.color.len() > 1),
            Target::Copies => self.selected.as_ref().is_some_and(|p| p.max_copies > 1),
            Target::Save | Target::Default => self
                .selected
                .as_ref()
                .is_some_and(|p| p.supports(&self.options)),
            Target::Cancel(dest, id) | Target::JobInfo(dest, id) => {
                find_job(&self.snapshot.jobs, dest, *id).is_some_and(|j| target.job_allowed(j))
            }
            // The service takes one change at a time: a hold or release waits
            // for whatever is running, a refresh included.
            Target::Hold(dest, id) | Target::Release(dest, id) => {
                !self.busy()
                    && find_job(&self.snapshot.jobs, dest, *id)
                        .is_some_and(|j| target.job_allowed(j))
            }
            Target::Add => {
                seeddesk_printing::valid_name(self.name.text())
                    && seeddesk_printing::valid_address(self.address.text())
            }
            Target::Previous => self.page > 0,
            Target::Next => self.page < self.last_page(),
            Target::ForgetMissing => {
                self.tab == Tab::Printers
                    && self.selected.is_none()
                    && self.missing_drafts().is_some()
            }
            _ => true,
        }
    }
    pub fn button_state(&self, target: &Target) -> ButtonState {
        if !self.enabled(target) {
            ButtonState::Disabled
        } else if self.pressed.as_ref() == Some(target) {
            ButtonState::Pressed
        } else if self.hover.as_ref() == Some(target) {
            ButtonState::Hovered
        } else {
            ButtonState::Idle
        }
    }
    pub fn hovered_button_state(&self) -> Option<ButtonState> {
        self.hover.as_ref().map(|t| self.button_state(t))
    }
    pub fn pointer_moved(&mut self, x: f64, y: f64) -> bool {
        self.pointer = Some((x, y));
        let adopted = self.protect_pointer();
        let layout = view::compute(self);
        let target = layout.target(x, y);
        let part = (target == Some(Target::Copies))
            .then(|| layout.copies_layout(self).and_then(|n| n.hit(x, y)))
            .flatten();
        let changed = adopted || target != self.hover || part != self.copies_hovered;
        self.hover = target;
        self.copies_hovered = part;
        changed
    }
    pub fn pointer_left(&mut self) -> bool {
        self.pointer = None;
        self.stable.release();
        self.protect_pointer();
        self.pressed_identity = None;
        self.hover = None;
        self.pressed = None;
        self.copies_hovered = None;
        self.copies_pressed = None;
        true
    }
    pub fn press(&mut self, x: f64, y: f64) -> bool {
        self.pointer = Some((x, y));
        self.protect_pointer();
        if self.stable.protected() {
            self.stable.press(());
        }
        let layout = view::compute(self);
        self.pressed = layout.target(x, y).filter(|t| self.enabled(t));
        self.pressed_identity = self
            .pressed
            .as_ref()
            .and_then(|target| self.control_identity(target));
        // An arrow of the copies field steps it once at the press, as the
        // arrows of every shared number field do, and gives it the keys.
        if self.pressed == Some(Target::Copies) {
            if let Some(part) = layout
                .copies_layout(self)
                .and_then(|n| n.hit(x, y))
                .filter(|part| matches!(part, Part::Up | Part::Down))
            {
                self.field = Target::Copies;
                self.copies.press(part);
                self.copies_pressed = Some(part);
                self.take_copies();
            }
        }
        true
    }
    pub fn release(&mut self, x: f64, y: f64) -> bool {
        self.copies_pressed = None;
        if let Some(target) = self.pressed.take() {
            if view::compute(self).target(x, y).as_ref() == Some(&target)
                && self.enabled(&target)
                && self.pressed_identity == self.control_identity(&target)
            {
                self.activate(target);
            }
        }
        self.pressed_identity = None;
        self.stable.release();
        self.pointer = Some((x, y));
        self.protect_pointer();
        true
    }
    pub fn set_job_held(&mut self, destination: String, id: u32, held: bool) {
        if self.busy()
            || self.read_failed
            || !find_job(&self.authority().jobs, &destination, id).is_some_and(|j| {
                if held {
                    j.can_hold()
                } else {
                    j.can_release()
                }
            })
        {
            return;
        }
        self.begin_using(
            Task::SetHeld {
                destination,
                id,
                held,
            },
            d("Asking the printing service to change this job…"),
            service::start,
        );
    }

    pub fn activate(&mut self, target: Target) {
        self.activate_using(target, service::start);
    }
    fn activate_using(
        &mut self,
        target: Target,
        start: impl FnOnce(Task, seeddesk_printing::Client) -> Receiver<Result<Answer, DeferredText>>,
    ) {
        if !self.target_available(&target) {
            return;
        }
        if target != Target::Refresh {
            self.keeper.acknowledge();
        }
        // The selected queue's unsaved choices stay its own while the person
        // looks at another tab, and come back when they return to it.
        if target.tab().is_some() || target == Target::Back {
            self.stash_selected();
        }
        if self.preference_failure.take().is_some() {
            self.show_snapshot_message();
        }
        if target.keeps_its_place()
            || matches!(target, Target::Back | Target::Previous | Target::Next)
        {
            self.explicit_structure();
        }
        if target.keeps_its_place() {
            self.navigation = self.navigation.wrapping_add(1);
        }
        // Commit typed copies before other presses so Save/Print use the displayed value;
        // Refresh and Select preserve raw typed text (kept in the outgoing queue's draft).
        let retains_copies = target == Target::Refresh || matches!(&target, Target::Select(_));
        if target != Target::Copies && !retains_copies {
            self.leave_copies();
        }
        match target {
            Target::Printers | Target::Jobs | Target::AddTab => {
                self.tab = target.tab().unwrap();
                self.page = 0;
                self.selected = None;
                self.selected_job = None;
                self.removing = None;
            }
            Target::Refresh => {
                self.removing = None;
                if self.keeper.look_failed() {
                    self.keeper.look();
                }
                self.begin_using(Task::Refresh, d("Reading printers and your jobs…"), start);
            }
            Target::Discover => self.begin_using(
                Task::Discover,
                d("Asking the printing service and the network for printers. This takes a few seconds…"),
                start,
            ),
            Target::Select(name) => self.begin_using(
                Task::Select(name),
                d("Reading this printer's supported options…"),
                start,
            ),
            Target::Back => self.leave_selected(),
            Target::Address(uri) => {
                self.suggest_name(&uri);
                self.address.set(uri);
            }
            Target::Name | Target::Manual | Target::Copies => self.field = target,
            Target::Add => self.begin_using(
                Task::Add {
                    name: self.name.text().into(),
                    address: self.address.text().into(),
                },
                d("Adding a system printer. Complete the system authorization prompt if one appears…"),
                start,
            ),
            Target::Save | Target::Default => {
                if let Some(printer) = self.selected.clone() {
                    self.begin_using(
                        Task::Preferences {
                            printer: Box::new(printer),
                            options: self.options.clone(),
                            default: target == Target::Default,
                        },
                        d("Saving your print preferences…"),
                        start,
                    );
                }
            }
            Target::TestPage => {
                if let Some(printer) = self.selected.clone() {
                    self.begin_using(
                        Task::TestPage {
                            printer: Box::new(printer),
                            options: self.options.clone(),
                        },
                        d("Sending one SeedDesk test page…"),
                        start,
                    );
                }
            }
            Target::Remove => {
                self.removing = self.selected.as_ref().map(|p| p.name.clone());
                self.removing_printer = self.selected.clone();
                self.pressed = None;
            }
            Target::KeepPrinter => {
                self.removing = None;
                self.removing_printer = None;
            }
            Target::ConfirmRemove => {
                let name = self.removing.take();
                if let Some(printer) = self.removing_printer.take().filter(|printer| {
                    name.as_ref() == Some(&printer.name)
                        && self.selected.as_ref().is_some_and(|p| {
                            p.name == printer.name && p.identity == printer.identity
                        })
                }) {
                    self.begin_using(
                        Task::Remove(Box::new(printer)),
                        d("Removing the system printer. Complete the system authorization prompt if one appears…"),
                        start,
                    );
                }
            }
            Target::Cancel(destination, id) => self.begin_using(
                Task::Cancel { destination, id },
                d("Asking the printing service to cancel this job…"),
                start,
            ),
            Target::Hold(destination, id) => self.set_job_held(destination, id, true),
            Target::Release(destination, id) => self.set_job_held(destination, id, false),
            Target::JobInfo(destination, id) => {
                if let Some(job) = find_job(&self.snapshot.jobs, &destination, id) {
                    self.message = job_message(job);
                    self.failed = false;
                    self.selected_job = Some((destination, id));
                }
            }
            Target::Media | Target::Sides | Target::Color => {
                if let Some(p) = &self.selected {
                    let (value, list) = match target {
                        Target::Media => (&mut self.options.media, &p.media),
                        Target::Sides => (&mut self.options.sides, &p.sides),
                        _ => (&mut self.options.color, &p.color),
                    };
                    cycle(value, list);
                }
            }
            Target::Previous => self.page = self.page.saturating_sub(1),
            Target::Next => self.page = self.page.saturating_add(1).min(self.last_page()),
            Target::ForgetMissing => {
                if let Some(names) = self.missing_drafts() {
                    for name in names {
                        self.drafts.remove(&name);
                    }
                }
                self.show_snapshot_message();
            }
        }
    }
    /// Show `printer`'s preferences: the unsaved choices kept for it, or else
    /// the defaults it reports. The copies field takes its limit and its
    /// number of copies, exactly as it was typed when that was kept.
    /// Show the tab a search result is on, as pressing it does. A tab already showing keeps what is
    /// open on it.
    fn reveal_setting(&mut self, setting: &str) -> bool {
        let target = match setting {
            "Add a printer" | "Discover driverless printers" | "IPP" => Target::AddTab,
            "Your print jobs" | "Cancel a print job" => Target::Jobs,
            "Default printer" | "Paper" | "Sides" | "Color printing" | "Copies"
            | "Print a test page" | "Remove a printer" => Target::Printers,
            _ => return false,
        };
        if target.tab() != Some(self.tab) {
            self.activate(target);
        }
        true
    }
    pub fn show_printer(&mut self, printer: Printer) {
        if self
            .selected
            .as_ref()
            .is_some_and(|p| p.name == printer.name)
        {
            self.selected = Some(printer);
            return;
        }
        self.stash_selected();
        self.preference_failure = None;
        if self.field == Target::Copies {
            self.field = Target::Manual;
        }
        self.options = printer.defaults.clone();
        self.copies = copies_field(self.options.copies, &printer);
        self.take_copies();
        if let Some(draft) = self.drafts.remove(&printer.name) {
            let confirmed = draft.made_for(printer.identity.as_ref(), self.seen(&printer.name));
            self.options = draft.options;
            self.copies = copies_field(self.options.copies, &printer);
            self.copies.field_mut().set(draft.copies);
            if draft.editing_copies {
                self.field = Target::Copies;
            }
            if let Some(failure) = draft.failure {
                self.preference_failure = Some(failure.clone());
                self.message = failure;
                self.failed = true;
            } else if !confirmed {
                // Kept from an earlier window, or from a queue of this name
                // that went away: shown, never sent before the person looks.
                self.message = loc::deferred(
                    "These choices for {name} were kept from earlier and are not saved yet. Check them, then press Save my preferences.",
                    &[("name", &printer.name)],
                );
                self.failed = true;
            }
        }
        self.selected = Some(printer);
    }

    fn seen(&self, name: &str) -> Option<u64> {
        self.control_identities
            .current
            .get(&ObservedControlKey::Queue(name.to_owned()))
            .copied()
    }

    /// The selected queue's choices, unless they are just its defaults.
    fn editor_draft(&self) -> Option<(&str, QueueDraft)> {
        let printer = self.selected.as_ref()?;
        let draft = QueueDraft {
            seen: self.seen(&printer.name),
            identity: printer.identity.clone(),
            options: self.options.clone(),
            copies: self.copies.text().to_owned(),
            editing_copies: self.field == Target::Copies,
            reported: printer.defaults.clone(),
            failure: self.preference_failure.clone(),
        };
        let typed = copies_field(printer.defaults.copies, printer).text() != draft.copies;
        (draft.options != printer.defaults || typed || draft.failure.is_some())
            .then_some((printer.name.as_str(), draft))
    }

    fn stash_selected(&mut self) {
        let Some(name) = self.selected.as_ref().map(|p| p.name.clone()) else {
            return;
        };
        match self.editor_draft().map(|(_, draft)| draft) {
            Some(draft) => {
                self.drafts.insert(name, draft);
            }
            None => {
                self.drafts.remove(&name);
            }
        }
    }

    /// Back to the list, keeping the printer's unsaved choices for its return.
    fn leave_selected(&mut self) {
        self.stash_selected();
        self.selected = None;
        self.navigation = self.navigation.wrapping_add(1);
    }

    /// Propose a name for the queue of the printer found at `address`, unless
    /// the person typed one.
    fn suggest_name(&mut self, address: &str) {
        if !self.name.text().is_empty() && self.name.text() != self.suggested_name {
            return;
        }
        let suggested = self
            .discovered
            .iter()
            .find(|device| device.address == address)
            .and_then(|device| queue_name(&device.model, &self.authority().printers))
            .unwrap_or_default();
        self.name.set(suggested.clone());
        self.suggested_name = suggested;
    }

    /// Whether `printer` matches the save target by `name` and scheduler occurrence `identity`
    /// (when present).
    fn sent_to(
        printer: &Printer,
        name: &str,
        identity: Option<&seeddesk_printing::QueueIdentity>,
    ) -> bool {
        printer.name == name && (identity.is_none() || printer.identity.as_ref() == identity)
    }

    /// `name` is this account's default printer from now on; the list says so
    /// without waiting for the next reading.
    fn default_saved(&mut self, name: &str) {
        self.snapshot.default = Some(name.to_owned());
        if let Some(latest) = &mut self.latest {
            Arc::make_mut(latest).default = Some(name.to_owned());
        }
    }

    /// `sent` is now what the queue occurrence `identity` prints with. Newer edits, and a
    /// replacement queue under the same name, stay unsaved.
    fn preferences_saved(
        &mut self,
        name: &str,
        identity: Option<&seeddesk_printing::QueueIdentity>,
        sent: &Options,
    ) {
        if let Some(printer) = self
            .selected
            .as_mut()
            .filter(|p| Self::sent_to(p, name, identity))
        {
            printer.defaults = sent.clone();
            self.preference_failure = None;
        }
        if self.drafts.get(name).is_some_and(|draft| {
            draft.options == *sent && (identity.is_none() || draft.identity.as_ref() == identity)
        }) {
            self.drafts.remove(name);
        }
    }

    /// Saving `sent` as the preferences of `name`'s occurrence `identity`
    /// failed: the failure stays with that queue's choices, wherever the
    /// person is now.
    fn preferences_failed(
        &mut self,
        name: String,
        identity: Option<seeddesk_printing::QueueIdentity>,
        sent: Options,
        failure: DeferredText,
    ) {
        if self
            .selected
            .as_ref()
            .is_some_and(|p| Self::sent_to(p, &name, identity.as_ref()))
        {
            self.preference_failure = Some(failure);
            return;
        }
        let seen = self.seen(&name);
        self.drafts
            .entry(name)
            .or_insert_with(|| QueueDraft {
                seen,
                identity,
                copies: sent.copies.to_string(),
                editing_copies: false,
                reported: sent.clone(),
                options: sent,
                failure: None,
            })
            .failure = Some(failure);
    }

    #[cfg(test)]
    pub(crate) fn keep_with_for_test(&mut self, keeper: Keeper) {
        self.keeper = keeper;
    }
    #[cfg(test)]
    pub(crate) fn run_keeper_for_test(&self) -> usize {
        self.keeper.run_held_for_test()
    }

    pub fn has_draft(&self, name: &str) -> bool {
        self.drafts.contains_key(name)
            || self
                .editor_draft()
                .is_some_and(|(selected, _)| selected == name)
    }

    pub fn missing_drafts(&self) -> Option<Vec<String>> {
        if self.read_failed || self.latest.is_none() {
            return None;
        }
        let missing: Vec<_> = self
            .drafts
            .keys()
            .filter(|name| !self.authority().printers.iter().any(|p| p.name == **name))
            .cloned()
            .collect();
        (!missing.is_empty()).then_some(missing)
    }

    pub fn kept(&self) -> Kept {
        let mut kept = Kept::default();
        for (name, draft) in &self.drafts {
            kept.insert(name, draft);
        }
        if let Some((name, draft)) = self.editor_draft() {
            kept.insert(name, &draft);
        }
        kept.setup = Setup {
            name: self.name.text().to_owned(),
            address: self.address.text().to_owned(),
        };
        kept
    }

    fn show_snapshot_message(&mut self) {
        self.message = self.snapshot_message();
        self.failed = self.selected_job.is_none()
            && self.selected.is_none()
            && self.keeper.notice().is_some_and(|(_, failure)| failure);
    }

    fn poll_keeper(&mut self) -> bool {
        let mut changed = false;
        if let Some(found) = self.keeper.take_look() {
            self.take_in(found);
            changed = true;
        }
        if self.keeper.poll() {
            changed = true;
            if let Some((notice, true)) = self.keeper.notice() {
                self.message = notice;
                self.failed = true;
            }
        }
        if self.keeper.wants_current() {
            let current = self.kept();
            self.keeper.publish_if_changed(current);
        }
        changed
    }

    /// Show again the choices earlier windows kept, each copy only when none
    /// of its choices would replace one this window holds; such a copy stays
    /// on the disk for the next window.
    fn take_in(&mut self, found: Vec<(seeddesk_app_documents::document::recovery::Orphan, Kept)>) {
        let mut current = self.kept();
        for (orphan, kept) in found {
            let selected = self
                .selected
                .as_ref()
                .is_some_and(|p| kept.queues.contains_key(&p.name));
            if selected || !Keeper::fits(&current, &kept) {
                self.keeper.leave_for_later(orphan);
                continue;
            }
            for (name, queue) in &kept.queues {
                self.drafts
                    .insert(name.clone(), QueueDraft::recovered(queue.clone()));
                current.queues.insert(name.clone(), queue.clone());
            }
            if !kept.setup.is_empty() {
                self.name.set(kept.setup.name.clone());
                self.address.set(kept.setup.address.clone());
                current.setup = kept.setup.clone();
            }
            self.keeper.adopt(orphan, &kept);
        }
        self.show_snapshot_message();
    }

    pub fn close_state(&self) -> CloseState {
        self.keeper.close_state(&self.kept())
    }

    pub fn prepare_close(&mut self) {
        let current = self.kept();
        self.keeper.prepare_close(current);
    }

    pub fn cancel_close(&mut self) {
        self.keeper.cancel_close();
    }

    pub fn keep_again(&mut self) {
        let current = self.kept();
        self.keeper.retry(current);
    }

    pub fn discard_drafts(&mut self) {
        self.drafts.clear();
        if let Some(printer) = &self.selected {
            self.options = printer.defaults.clone();
            self.copies = copies_field(self.options.copies, printer);
            self.preference_failure = None;
            if self.field == Target::Copies {
                self.field = Target::Manual;
            }
        }
        self.name.set("");
        self.address.set("");
        self.keeper.retry(Kept::default());
    }
    fn take_copies(&mut self) {
        self.options.copies = self.copies.value().round().clamp(1.0, f64::from(u32::MAX)) as u32;
    }
    fn leave_copies(&mut self) {
        if self.field == Target::Copies {
            self.copies.commit();
            self.take_copies();
            self.field = Target::Manual;
        }
    }
    pub fn copies_has_keys(&self) -> bool {
        self.field == Target::Copies
            && self.tab == Tab::Printers
            && self.removing.is_none()
            && (!self.busy() || self.work.is_observation())
            && self.selected.as_ref().is_some_and(|p| p.max_copies > 1)
    }
    pub fn copies_layout(&self) -> Option<number_field::Layout> {
        view::compute(self).copies_layout(self)
    }
    /// Over the copies field, wheel `notches` step the copies (like any shared number field);
    /// anywhere else, `rows` scroll the page.
    pub fn wheel_at(&mut self, x: f64, y: f64, notches: i32, rows: isize) -> bool {
        if self.enabled(&Target::Copies)
            && self
                .copies_layout()
                .is_some_and(|layout| layout.frame.holds(x, y))
        {
            self.copies.wheel(notches);
            self.take_copies();
            return true;
        }
        self.scroll_by(rows)
    }
    fn copies_key(
        &mut self,
        key: Key,
        modifiers: TextFieldModifiers,
        typed: Option<&str>,
    ) -> Option<bool> {
        let step = match key {
            Key::Up => Some(keys::Key::Up),
            Key::Down => Some(keys::Key::Down),
            Key::PageUp => Some(keys::Key::PageUp),
            Key::PageDown => Some(keys::Key::PageDown),
            _ => None,
        };
        if let Some(step) = step {
            self.copies.key(step);
            self.take_copies();
            return Some(true);
        }
        match key {
            Key::Enter | Key::Tab(_) => {
                self.copies.commit();
                self.take_copies();
                Some(true)
            }
            // With nothing typed to give back, Escape is the page's.
            Key::Escape => self.copies.revert().then_some(true),
            Key::Character => {
                if let Some(typed) =
                    typed.filter(|_| !modifiers.control && !modifiers.alt && !modifiers.logo)
                {
                    self.copies.insert(typed);
                }
                Some(true)
            }
            Key::Field(field_key) => {
                self.copies.field_mut().key(field_key, modifiers);
                Some(true)
            }
            _ => None,
        }
    }
    pub fn scroll_by(&mut self, rows: isize) -> bool {
        if !self.busy() {
            self.explicit_structure();
            self.page = if rows < 0 {
                self.page.saturating_sub(1)
            } else {
                self.page.saturating_add(1).min(self.last_page())
            };
        }
        true
    }
    fn last_page(&self) -> usize {
        let (count, page_size) = match self.tab {
            Tab::Add => (
                self.discovered.len(),
                view::discovery_page_size(self.height),
            ),
            Tab::Jobs => (self.snapshot.jobs.len(), view::list_page_size(self.height)),
            Tab::Printers => (
                self.snapshot.printers.len(),
                view::list_page_size(self.height),
            ),
        };
        count.saturating_sub(1) / page_size
    }
    /// Compositor configures arrive between press and release at the same size on activation; do
    /// not discard held presses here or the first click on an unfocused window is swallowed.
    pub fn appearance_changed(&mut self) {
        self.message.refresh();
        if let Some(message) = &mut self.preference_failure {
            message.refresh();
        }
        self.pointer_left();
    }

    pub fn resized(&mut self, width: i32, height: i32) {
        let (width, height) = (width.max(700), height.max(560));
        if (width, height) == (self.width, self.height) {
            return;
        }
        self.width = width;
        self.height = height;
        self.page = self.page.min(self.last_page());
        // The controls have moved, so the press no longer aims at what it hit.
        self.pressed = None;
        self.pressed_identity = None;
        self.stable.release();
        self.protect_pointer();
    }
    /// Keyboard focus arrives between press and release when clicking an unfocused window; must not
    /// discard the in-flight press.
    pub fn typing_here(&mut self, _: bool) -> bool {
        false
    }

    fn setup_field(&self) -> &Field {
        if self.field == Target::Name {
            &self.name
        } else {
            &self.address
        }
    }

    fn setup_field_mut(&mut self) -> &mut Field {
        if self.field == Target::Name {
            &mut self.name
        } else {
            &mut self.address
        }
    }

    pub fn paste_target(&self) -> Option<PasteTarget> {
        if self.tab != Tab::Add
            || self.busy()
            || !matches!(self.field, Target::Name | Target::Manual)
        {
            return None;
        }
        Some(PasteTarget {
            target: self.field.clone(),
            field: self.setup_field().clone(),
        })
    }

    pub fn pasted(&mut self, target: &PasteTarget, text: &str) -> bool {
        if self.paste_target().as_ref() != Some(target) {
            return false;
        }
        let text: String = text.chars().filter(|c| !c.is_control()).collect();
        let field = if target.target == Target::Name {
            &mut self.name
        } else {
            &mut self.address
        };
        if field.text().len() - field.selected().len() + text.len() > 1024 {
            self.paste_failed(loc::text("That clipboard text is too long for this field."));
            return true;
        }
        field.insert(&text)
    }

    pub fn paste_failed(&mut self, message: impl Into<DeferredText>) {
        self.message = message.into();
        self.failed = true;
    }

    pub fn key(&mut self, key: Key, modifiers: TextFieldModifiers, typed: Option<&str>) -> bool {
        if self.copies_has_keys() {
            if let Some(answered) = self.copies_key(key, modifiers, typed) {
                return answered;
            }
        }
        if self.tab != Tab::Add || self.busy() {
            if key == Key::Escape && self.removing.take().is_none() {
                self.navigation = self.navigation.wrapping_add(1);
                self.explicit_structure();
                self.stash_selected();
                self.selected = None;
                if self.field == Target::Copies {
                    self.field = Target::Manual;
                }
            }
            return true;
        }
        if matches!(key, Key::Tab(_)) {
            self.field = if self.field == Target::Name {
                Target::Manual
            } else {
                Target::Name
            };
            return true;
        }
        let field = self.setup_field_mut();
        match key {
            Key::Character => {
                if let Some(text) = typed {
                    if field.text().len() - field.selected().len() + text.len() <= 1024
                        && !modifiers.control
                        && !modifiers.alt
                        && !modifiers.logo
                    {
                        field.insert(text);
                    }
                }
            }
            Key::Field(key) => {
                field.key(key, modifiers);
            }
            _ => {}
        }
        true
    }
}
/// A name CUPS takes for the queue of a printer calling itself `model`, and
/// that none of `printers` has. CUPS does not tell names apart by case.
fn queue_name(model: &str, printers: &[Printer]) -> Option<String> {
    let mut name = String::new();
    for letter in model.chars() {
        if letter.is_ascii_alphanumeric() || "-.".contains(letter) {
            name.push(letter);
        } else if !name.ends_with('_') {
            name.push('_');
        }
    }
    let mut name = name.trim_matches(['_', '-', '.']).to_owned();
    // Room for the number that tells it from a printer already here.
    name.truncate(120);
    let taken = |name: &str| printers.iter().any(|p| p.name.eq_ignore_ascii_case(name));
    let free = if taken(&name) {
        (2..)
            .map(|number| format!("{name}_{number}"))
            .find(|name| !taken(name))?
    } else {
        name
    };
    seeddesk_printing::valid_name(&free).then_some(free)
}
fn cycle(value: &mut String, list: &[String]) {
    if !list.is_empty() {
        let i = list.iter().position(|s| s == value).unwrap_or(0);
        *value = list[(i + 1) % list.len()].clone();
    }
}

impl seeddesk_app_widgets::field_input::Host for App {
    fn insert_field_text(&mut self, text: &str) -> bool {
        if self.copies_has_keys() {
            return self.copies.insert(text);
        }
        let Some(target) = self.paste_target() else {
            return false;
        };
        self.pasted(&target, text)
    }

    fn text_field(&self) -> Option<seeddesk_app_widgets::field_input::View<'_>> {
        if self.copies_has_keys() {
            // The copies field's own line, short of its arrows, so a press
            // lands on the digit drawn under the pointer.
            let area = self.copies_layout()?.content;
            return Some(view::field_style().view(&self.text, self.copies.field(), area));
        }
        if self.tab != Tab::Add || self.busy() {
            return None;
        }
        let area = view::compute(self)
            .controls
            .into_iter()
            .find(|c| c.target.as_ref() == Some(&self.field))
            .map(|c| view::field_text(c.area))?;
        Some(view::field_style().view(&self.text, self.setup_field(), area))
    }
    fn focus_text_field_at(&mut self, x: f64, y: f64) -> bool {
        // The copies row takes a press as its field's, except on the arrows,
        // which are the page's to step it with.
        let layout = view::compute(self);
        let on_copies_arrow = layout
            .copies_layout(self)
            .and_then(|number| number.hit(x, y))
            .is_some_and(|part| matches!(part, Part::Up | Part::Down));
        if layout.target(x, y) == Some(Target::Copies)
            && self.enabled(&Target::Copies)
            && !on_copies_arrow
        {
            self.field = Target::Copies;
            return true;
        }
        if self.tab != Tab::Add || self.busy() {
            return false;
        }
        if let Some(target @ (Target::Name | Target::Manual)) = layout.target(x, y) {
            self.field = target;
            true
        } else {
            false
        }
    }
    fn text_field_mut(&mut self) -> Option<&mut Field> {
        if self.copies_has_keys() {
            return Some(self.copies.field_mut());
        }
        (self.tab == Tab::Add && !self.busy()).then(|| self.setup_field_mut())
    }
    /// A paste into a field that brought nothing says why, in the words
    /// Printer Control's own clipboard reader used.
    fn text_field_paste_failed(&mut self, failure: PasteFailure) {
        self.paste_failed(loc::text(match failure {
            PasteFailure::Unsuitable => "The clipboard does not contain plain text.",
            PasteFailure::Unreadable => {
                "The clipboard did not finish sending text. Copy the text and try again."
            }
            PasteFailure::TooLong => "That clipboard text is too long for this field.",
        }));
    }
}

impl App {
    fn command_targets(&self) -> Vec<(Target, String)> {
        let mut targets: Vec<_> = [
            (Target::Printers, "Printers"),
            (Target::Jobs, "Print jobs"),
            (Target::AddTab, "Add printer"),
            (Target::Refresh, "Refresh printers"),
            (Target::Discover, "Discover printers"),
            (Target::Manual, "Enter printer address"),
            (Target::Add, "Add this printer"),
            (Target::Save, "Save printer settings"),
            (Target::Default, "Make default printer"),
            (Target::TestPage, "Print test page"),
            (Target::Remove, "Remove printer"),
            (Target::ConfirmRemove, "Confirm printer removal"),
            (Target::KeepPrinter, "Keep printer"),
            (Target::Media, "Choose paper size"),
            (Target::Sides, "Choose printing sides"),
            (Target::Color, "Choose print color"),
            (Target::Copies, "Choose number of copies"),
            (Target::Back, view::BACK),
            (Target::Previous, "Previous page"),
            (Target::Next, "Next page"),
            (Target::ForgetMissing, "Forget changes for missing printers"),
        ]
        .into_iter()
        .map(|(t, key)| {
            let name = if t == Target::Back {
                super::text(key)
            } else {
                loc::text(key)
            };
            (t, name.into())
        })
        .collect();
        targets.extend(self.snapshot.printers.iter().map(|p| {
            (
                Target::Select(p.name.clone()),
                loc::format("Select {value}", &[("value", &p.name)]),
            )
        }));
        for job in &self.snapshot.jobs {
            let id = job.id.to_string();
            let args = [("value", id.as_str()), ("value2", job.destination.as_str())];
            for (make, template) in [
                (
                    Target::JobInfo as fn(String, u32) -> Target,
                    "Show job {value} on {value2}",
                ),
                (Target::Cancel, "Cancel job {value} on {value2}"),
                (Target::Hold, "Hold job {value} on {value2}"),
                (Target::Release, "Release job {value} on {value2}"),
            ] {
                targets.push((
                    make(job.destination.clone(), job.id),
                    loc::format(template, &args),
                ));
            }
        }
        targets.extend(self.discovered.iter().map(|device| {
            (
                Target::Address(device.address.clone()),
                loc::format("Use {value}", &[("value", &device.address)]),
            )
        }));
        targets
    }
    pub fn command_table(&self) -> seeddesk_app_widgets::commands::Table<u32> {
        use seeddesk_app_drawing::icon::Common;
        use seeddesk_app_widgets::commands::{Command, Table};
        let targets = self.command_targets();
        let keys: Vec<_> = targets
            .iter()
            .map(|(target, _)| (target.clone(), self.control_identity(target)))
            .collect();
        let mut identities = self.command_ids.borrow_mut();
        identities.reconcile(keys.iter().cloned());
        Table::new(
            targets
                .into_iter()
                .zip(keys)
                .filter_map(|((target, name), key)| {
                    identities.action(&key).map(|action| {
                        Command::new(action, name, Common::Grip).enabled(self.enabled(&target))
                    })
                }),
        )
    }
    pub fn run_table_command(&mut self, action: u32) -> bool {
        if !self.command_table().get(action).is_some_and(|c| c.enabled) {
            return false;
        }
        let target = self
            .command_ids
            .borrow()
            .key(action)
            .map(|(target, _)| target.clone());
        let Some(target) = target else {
            return false;
        };
        self.activate(target);
        true
    }
}

/// The Printers page as one page of the window: translates window events into
/// calls on [`App`]. Shared clipboard pastes route through [`App`]'s own
/// text-field host so field rules stay enforced.
pub struct PrintersPage {
    app: App,
}

impl PrintersPage {
    pub fn new(text: Text) -> Self {
        Self {
            app: App::new(text),
        }
    }

    #[cfg(test)]
    pub fn from_app(app: App) -> Self {
        Self { app }
    }

    #[cfg(test)]
    pub fn app_mut(&mut self) -> &mut App {
        &mut self.app
    }
}

const UNSAVED: &str = "the printer choices";

impl Page for PrintersPage {
    /// On close, unsaved choices are persisted locally for the next Settings window, never
    /// auto-saved to the printing service;
    /// the close dialog only prompts if writing to disk fails.
    fn prepare_close(&mut self) {
        self.app.prepare_close();
    }
    fn cancel_close(&mut self) {
        self.app.cancel_close();
    }
    fn preclose(&self) -> Preclose<'_> {
        match self.app.close_state() {
            CloseState::Kept => Preclose::Clean,
            CloseState::Keeping => Preclose::Saving(loc::text(UNSAVED)),
            CloseState::Unsaved => Preclose::Unsaved(loc::text(UNSAVED)),
        }
    }
    fn save_before_close(&mut self) {
        self.app.keep_again();
    }
    fn discard_before_close(&mut self) {
        self.app.discard_drafts();
    }
    fn leave_wait_message(&self) -> Option<seeddesk_app_services::regional::OwnedMessage> {
        (self.app.close_state() == CloseState::Keeping).then(|| {
            loc::message(
                "Keeping your unsaved printer choices for the next time Settings opens…",
                &[],
            )
        })
    }
    fn commands(&self) -> seeddesk_app_widgets::commands::Table<u32> {
        self.app.command_table()
    }
    fn command(&mut self, _: &mut Input, action: u32) -> bool {
        self.app.run_table_command(action)
    }
    fn resized(&mut self, width: i32, height: i32) {
        self.app.resized(width, height);
    }
    fn appearance_changed(&mut self) {
        self.app.appearance_changed();
    }
    fn shown(&mut self, shown: bool) {
        self.app.shown(shown);
    }
    fn set_scale(&mut self, scale: i32) {
        self.app.text.set_scale(scale);
    }
    fn poll(&mut self, input: Option<&mut Input>, now: Instant) -> bool {
        let mut changed = self.app.poll();
        if let Some(input) = input {
            changed |= input.poll(&mut self.app, now);
        }
        changed
    }
    fn wait(&self) -> Option<Duration> {
        self.app
            .next_deadline()
            .map(|at| at.saturating_duration_since(Instant::now()))
    }
    fn paint(&mut self, canvas: &mut Canvas) {
        view::frame(canvas, &self.app);
    }
    fn key(&mut self, input: &mut Input, event: &KeyEvent, modifiers: Modifiers) -> bool {
        // Shift+Insert pastes, as it did in Printer Control.
        let (keysym, text_modifiers) =
            if modifiers.shift && !modifiers.ctrl && event.keysym == Keysym::Insert {
                (
                    Keysym::v,
                    TextFieldModifiers {
                        control: true,
                        ..TextFieldModifiers::default()
                    },
                )
            } else {
                (event.keysym, keys::modifiers(modifiers))
            };
        if input.key(
            &mut self.app,
            keysym.raw(),
            event.utf8.as_deref(),
            text_modifiers,
        ) {
            return true;
        }
        let field_modifiers = keys::modifiers(modifiers);
        let typed = keys::typed_text(event.keysym.raw(), event.utf8.as_deref(), field_modifiers);
        let key = key_of(event.keysym, modifiers).unwrap_or(Key::Character);
        if key == Key::Character && typed.is_none() {
            return false;
        }
        self.app.key(key, field_modifiers, typed.as_deref())
    }
    fn keyboard_focus(&mut self, input: &mut Input, focused: bool) -> bool {
        input.focus(&mut self.app, focused);
        self.app.typing_here(focused);
        true
    }
    fn pointer(
        &mut self,
        input: &mut Input,
        kind: &PointerEventKind,
        (x, y): (f64, f64),
        modifiers: Modifiers,
    ) -> bool {
        let text_handled = match kind {
            PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                input.motion(&mut self.app, x)
            }
            PointerEventKind::Press { button, serial, .. } if *button == BTN_LEFT => {
                input.clipboard.serial(*serial);
                input.press(&mut self.app, x, y, modifiers.shift)
            }
            PointerEventKind::Release { button, .. } if *button == BTN_LEFT => {
                input.release(&mut self.app)
            }
            _ => false,
        };
        if text_handled {
            return true;
        }
        match kind {
            PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                self.app.pointer_moved(x, y)
            }
            PointerEventKind::Leave { .. } => self.app.pointer_left(),
            PointerEventKind::Press { button, .. } if *button == BTN_LEFT => {
                self.app.pointer_moved(x, y) | self.app.press(x, y)
            }
            PointerEventKind::Release { button, .. } if *button == BTN_LEFT => {
                self.app.release(x, y)
            }
            PointerEventKind::Axis { vertical, .. } => {
                let wheel = Wheel::of(vertical);
                let rows = wheel.distance(view::WHEEL_ROWS, f64::from(view::role_row_height()));
                let notches = if wheel.notches != 0 {
                    wheel.notches
                } else {
                    i32::try_from(rows.signum()).unwrap_or(0)
                };
                rows != 0 && self.app.wheel_at(x, y, notches, rows)
            }
            PointerEventKind::Press { .. } | PointerEventKind::Release { .. } => false,
        }
    }
    fn reveal(&mut self, setting: &str) -> bool {
        self.app.reveal_setting(setting)
    }
    fn hovered_button_state(&mut self) -> Option<ButtonState> {
        self.app.hovered_button_state()
    }
    fn inspect(&mut self, x: f64, y: f64) -> Option<serde_json::Value> {
        serde_json::to_value(view::payload(&self.app, x, y)?).ok()
    }
    fn inventory(&mut self, max_nodes: u32) -> Option<serde_json::Value> {
        let inventory = view::inventory(&self.app, max_nodes);
        inventory
            .is_available()
            .then(|| serde_json::to_value(inventory).ok())
            .flatten()
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_paste_that_brought_nothing_says_why() {
        use seeddesk_app_widgets::field_input::Host;
        for (failure, words) in [
            (PasteFailure::Unsuitable, "plain text"),
            (PasteFailure::Unreadable, "did not finish"),
            (PasteFailure::TooLong, "too long"),
        ] {
            let mut app = empty_app();
            app.tab = Tab::Add;
            app.text_field_paste_failed(failure);
            assert!(app.failed, "{failure:?}");
            assert!(app.message.contains(words), "{failure:?}: {}", app.message);
        }
    }
    use crate::pages::printers::printing_fixture as fixture;
    use crate::test_support::keep_rendered;
    use seeddesk_app_drawing::geom::Rect;
    use seeddesk_app_ui::inventory::WorkState;
    use seeddesk_settings_ui::test_support::{command_by_name, rect_centre, CTRL, PLAIN};
    use seeddesk_ui::TextFieldKey;

    type AnswerSender = std::sync::mpsc::Sender<Result<Answer, DeferredText>>;

    #[track_caller]
    fn empty_app() -> App {
        App::empty(Text::new().unwrap())
    }

    #[track_caller]
    fn submit_doc(client: &seeddesk_printing::Client, printer: &Printer) -> u32 {
        client
            .submit(
                printer,
                &printer.defaults,
                fixture::DOCUMENT,
                &std::sync::atomic::AtomicBool::new(false),
            )
            .unwrap()
    }

    fn begin_channel(app: &mut App, task: Task, label: &str) -> AnswerSender {
        let (send, receive) = std::sync::mpsc::channel();
        app.begin_using(task, label, |_, _| receive);
        send
    }

    fn background_channel(app: &mut App) -> AnswerSender {
        let (send, receive) = std::sync::mpsc::channel();
        app.begin_background_using(|_, _| receive);
        send
    }

    fn activate_channel(app: &mut App, target: Target) -> AnswerSender {
        let (send, receive) = std::sync::mpsc::channel();
        app.activate_using(target, |_, _| receive);
        send
    }

    fn replace_field(app: &mut App, text: &str) {
        app.key(Key::Field(TextFieldKey::SelectAll), CTRL, None);
        app.key(Key::Character, PLAIN, Some(text));
    }

    #[track_caller]
    fn command_action(app: &App, name: &str) -> u32 {
        command_by_name(&app.command_table(), name).action
    }

    /// Wait on the worker channel for the reply, then end the post-change control settle
    /// immediately rather than sleeping.
    #[track_caller]
    fn settle(app: &mut App) {
        let deadline = Instant::now() + Duration::from_secs(8);
        app.poll();
        while app.busy() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "printing worker deadline: {}",
                app.message
            );
            app.work.wait_for_reply(remaining);
            app.poll();
        }
        app.stable_at = Instant::now();
    }
    #[track_caller]
    fn point(app: &App, target: &Target) -> (f64, f64) {
        let area = row_area(app, target);
        (f64::from(area.x + 8), f64::from(area.y + 8))
    }
    #[track_caller]
    fn hold(app: &mut App, target: &Target) -> (f64, f64) {
        let (x, y) = point(app, target);
        app.pointer_moved(x, y);
        app.press(x, y);
        (x, y)
    }
    #[track_caller]
    fn click_at(app: &mut App, (x, y): (f64, f64)) {
        app.pointer_moved(x, y);
        app.press(x, y);
        app.release(x, y);
    }
    #[track_caller]
    fn click(app: &mut App, target: Target) {
        click_at(app, point(app, &target));
    }
    fn has_control(app: &App, target: &Target) -> bool {
        view::compute(app)
            .controls
            .iter()
            .any(|c| c.target.as_ref() == Some(target))
    }

    #[test]
    fn removal_requires_confirmation_and_cancel_or_navigation_revokes_it() {
        let mut app = empty_app();
        app.snapshot = identity_snapshot(&["Alpha", "Beta"], &[("Alpha", 7)]);
        app.snapshot.default = Some("Alpha".into());
        app.selected = Some(app.snapshot.printers[0].clone());
        for target in [
            Target::KeepPrinter,
            Target::Jobs,
            Target::Printers,
            Target::AddTab,
        ] {
            app.tab = Tab::Printers;
            app.selected = Some(app.snapshot.printers[0].clone());
            click(&mut app, Target::Remove);
            assert!(!app.busy(), "opening confirmation cannot remove a printer");
            assert_eq!(app.removing.as_deref(), Some("Alpha"));
            assert!(!app.enabled(&Target::TestPage));
            click(&mut app, target);
            assert!(app.removing.is_none());
            app.activate_using(Target::ConfirmRemove, |_, _| {
                panic!("cancelled removal must not run")
            });
        }
        app.tab = Tab::Printers;
        app.selected = Some(app.snapshot.printers[0].clone());
        click(&mut app, Target::Remove);
        app.key(Key::Escape, PLAIN, None);
        assert!(app.removing.is_none());
        assert!(app.selected.is_some());
        app.selected.as_mut().unwrap().identity = Some(occurrence(7));
        click(&mut app, Target::Remove);
        app.selected
            .as_mut()
            .unwrap()
            .identity
            .as_mut()
            .unwrap()
            .printer_id = 8;
        app.activate_using(Target::ConfirmRemove, |_, _| {
            panic!("a replacement needs a fresh confirmation")
        });
        assert!(!app.busy());
        assert!(app.removing.is_none());
        click(&mut app, Target::Remove);
        let (send, receive) = std::sync::mpsc::channel();
        app.activate_using(Target::ConfirmRemove, |task, _| {
            assert!(matches!(task, Task::Remove(printer) if printer.name == "Alpha"));
            receive
        });
        assert!(app.busy());
        app.activate_using(Target::ConfirmRemove, |_, _| {
            panic!("one confirmation removes once")
        });
        send.send(Ok(Answer::Removed("Alpha".into()))).unwrap();
        app.poll();
        assert_eq!(app.snapshot.printers.len(), 1);
        assert_eq!(app.snapshot.printers[0].name, "Beta");
        assert!(app.snapshot.jobs.is_empty());
        assert!(app.snapshot.default.is_none());
        assert!(app.selected.is_none());
        assert!(app.message.contains("Alpha was removed"));
    }

    #[test]
    fn test_page_control_submits_to_the_selected_queue_and_requires_capabilities() {
        let fixture = fixture::Fixture::new();
        let client = fixture.client();
        let printer = client.printer("Fixture").unwrap();
        let mut app = empty_app();
        app.client = client;
        app.show_printer(printer);
        click(&mut app, Target::Copies);
        replace_field(&mut app, "4");
        app.key(Key::Enter, PLAIN, None);
        assert_eq!(app.options.copies, 4);
        assert!(app.enabled(&Target::TestPage));
        app.resized(700, 560);
        for target in [Target::TestPage, Target::Remove] {
            assert!(row_area(&app, &target).bottom() <= app.height - 88);
        }
        click(&mut app, Target::TestPage);
        settle(&mut app);
        assert!(app.message.contains("accepted as job 1"));
        assert!(app.selected.is_some());
        assert_eq!(
            app.options.copies, 4,
            "a test page must not change preferences"
        );
        assert_eq!(app.copies.text(), "4");
        app.selected.as_mut().unwrap().formats.clear();
        assert!(!app.enabled(&Target::TestPage));
        assert!(app.enabled(&Target::Remove));
        app.selected
            .as_mut()
            .unwrap()
            .formats
            .push("application/pdf".into());
        app.options.media.clear();
        assert!(!app.enabled(&Target::TestPage));
    }

    #[test]
    fn the_copies_are_a_number_field_stepped_and_settled_inside_the_printers_limit() {
        let mut app = empty_app();
        let mut printer = identity_snapshot(&["Alpha"], &[]).printers.remove(0);
        printer.max_copies = 9;
        printer.defaults.copies = 2;
        app.show_printer(printer);
        assert_eq!((app.copies.text(), app.options.copies), ("2", 2));
        click(&mut app, Target::Copies);
        assert_eq!(app.field, Target::Copies);
        assert!(app.copies_has_keys());

        app.key(Key::Up, PLAIN, None);
        assert_eq!(app.options.copies, 3);
        app.key(Key::PageUp, PLAIN, None);
        assert_eq!(app.options.copies, 9, "it stops at the printer's maximum");
        app.key(Key::Down, PLAIN, None);
        assert_eq!(app.options.copies, 8);
        app.key(Key::PageDown, PLAIN, None);
        assert_eq!(app.options.copies, 1, "and at one");

        replace_field(&mut app, "x5");
        assert_eq!(app.copies.text(), "5", "only digits are typed");
        assert_eq!(app.options.copies, 1, "typing alone changes nothing");
        app.key(Key::Enter, PLAIN, None);
        assert_eq!(app.options.copies, 5);
        replace_field(&mut app, "40");
        app.key(Key::Tab(false), PLAIN, None);
        assert_eq!((app.copies.text(), app.options.copies), ("9", 9));

        replace_field(&mut app, "3");
        app.key(Key::Escape, PLAIN, None);
        assert_eq!((app.copies.text(), app.options.copies), ("9", 9));
        assert!(app.selected.is_some(), "the Escape was the field's");

        let number = app
            .copies_layout()
            .expect("the copies field is on the page");
        click_at(&mut app, rect_centre(number.down));
        assert_eq!(app.options.copies, 8);
        click_at(&mut app, rect_centre(number.up));
        click_at(&mut app, rect_centre(number.up));
        assert_eq!(app.options.copies, 9, "the arrow stops at the maximum");
        let (x, y) = rect_centre(number.content);
        assert!(app.wheel_at(x, y, 3, 3));
        assert_eq!(app.options.copies, 6);
        assert!(app.wheel_at(x, y, -1, -3));
        assert_eq!(app.options.copies, 7);
        assert_eq!(app.field, Target::Copies);

        let mut input = seeddesk_app_widgets::field_input::Input::new(
            seeddesk_app_widgets::field_input::Clipboard::default(),
        );
        input.focus(&mut app, true);
        let (x, y) = rect_centre(number.up);
        assert!(
            !input.press(&mut app, x, y, false),
            "an arrow is not the line"
        );
        let (x, y) = rect_centre(number.content);
        assert!(input.press(&mut app, x, y, false));
        input.release(&mut app);

        let inventory = view::inventory(&app, 256);
        let copies = inventory
            .nodes
            .iter()
            .find(|node| node.control_id.as_deref() == Some("printer-copies"))
            .expect("the copies field is observed");
        assert_eq!(copies.role, number_field::ROLE);
        assert_eq!(copies.label, "Copies: 7 (maximum 9)");
        assert_eq!(copies.value, app.copies.inventory_value());
        assert_eq!(copies.interaction.focused, Some(true));
        for label in [number_field::UP_LABEL, number_field::DOWN_LABEL] {
            assert!(
                inventory
                    .nodes
                    .iter()
                    .any(|node| node.role == number_field::ARROW_ROLE
                        && node.label == label
                        && node.interaction.supports_press),
                "{label}"
            );
        }

        replace_field(&mut app, "4");
        click(&mut app, Target::Remove);
        assert_eq!(app.options.copies, 4);
        assert_ne!(app.field, Target::Copies);
        assert!(!app.copies_has_keys());

        let mut single = empty_app();
        single.show_printer(identity_snapshot(&["Beta"], &[]).printers.remove(0));
        assert!(!single.enabled(&Target::Copies));
        click(&mut single, Target::Copies);
        assert_ne!(single.field, Target::Copies);
        single.key(Key::Up, PLAIN, None);
        assert_eq!(single.options.copies, 1);
        let number = single.copies_layout().expect("the copies field is shown");
        let (x, y) = rect_centre(number.content);
        single.wheel_at(x, y, -1, -3);
        assert_eq!(single.options.copies, 1);
    }

    #[test]
    fn clipboard_text_replaces_the_selection_in_each_setup_field() {
        let mut app = empty_app();
        app.tab = Tab::Add;
        for target in [Target::Name, Target::Manual] {
            app.field = target.clone();
            app.key(Key::Character, PLAIN, Some("old"));
            app.key(Key::Field(TextFieldKey::SelectAll), CTRL, None);
            let paste = app.paste_target().unwrap();
            let expected = if target == Target::Name {
                "Office"
            } else {
                "ipp://192.0.2.30:631/ipp/print"
            };
            assert!(app.pasted(&paste, &format!("{expected}\r\n")));
            let field = if target == Target::Name {
                &app.name
            } else {
                &app.address
            };
            assert_eq!(field.text(), expected);
            assert_eq!(field.caret(), expected.len());
            assert!(!field.has_selection());
        }
        assert!(app.enabled(&Target::Add));
        assert!(!app.busy(), "pasting never submits printer administration");
    }

    #[test]
    fn a_delayed_paste_cannot_replace_another_field_or_a_new_edit() {
        let mut app = empty_app();
        assert!(app.paste_target().is_none());
        app.tab = Tab::Add;
        app.field = Target::Manual;
        let paste = app.paste_target().unwrap();
        app.field = Target::Name;
        assert!(!app.pasted(&paste, "wrong field"));
        app.field = Target::Manual;
        app.key(Key::Character, PLAIN, Some("new"));
        assert!(!app.pasted(&paste, "stale"));
        let paste = app.paste_target().unwrap();
        let _worker = app.hold_work_for_test();
        assert!(!app.pasted(&paste, "busy"));
        assert_eq!(app.address.text(), "new");
        assert!(app.name.is_empty());
    }

    #[test]
    fn a_paste_keeps_the_field_limit_without_counting_replaced_text() {
        let mut app = empty_app();
        app.tab = Tab::Add;
        app.field = Target::Manual;
        app.address.set("a".repeat(1024));
        app.address.select_all();
        let paste = app.paste_target().unwrap();
        assert!(app.pasted(&paste, "replacement"));
        let paste = app.paste_target().unwrap();
        assert!(app.pasted(&paste, &"é".repeat(600)));
        assert_eq!(app.address.text(), "replacement");
        assert!(app.failed);
        assert!(app.message.contains("too long"));
    }

    #[test]
    fn shared_field_editing_preserves_paste_selection_undo_and_printer_field_limits() {
        use seeddesk_app_widgets::field_input::{Clipboard, Input};

        let mut app = empty_app();
        app.tab = Tab::Add;
        app.field = Target::Manual;
        app.address.set("ipp://192.0.2.30:631/ipp/print");
        let mut input = Input::new(Clipboard::default());
        input.focus(&mut app, true);
        input.poll(&mut app, Instant::now());
        assert!(input.key(&mut app, 0x61, None, CTRL));
        let target = app.paste_target().unwrap();
        assert!(app.pasted(&target, "ipp://192.0.2.40:631/ipp/print\n"));
        assert_eq!(app.address.text(), "ipp://192.0.2.40:631/ipp/print");
        assert!(input.key(&mut app, 0x7a, None, CTRL));
        assert_eq!(app.address.text(), "ipp://192.0.2.30:631/ipp/print");

        assert!(input.key(&mut app, 0x61, None, CTRL));
        assert!(input.key(&mut app, 0x61, Some(&"a".repeat(1024)), PLAIN));
        assert_eq!(app.address.text().len(), 1024);
        assert!(input.key(&mut app, 0x62, Some("b"), PLAIN));
        assert_eq!(app.address.text().len(), 1024);
        assert!(app.message.contains("too long"));

        let target = app.paste_target().unwrap();
        assert!(input.key(&mut app, 0xff51, None, PLAIN));
        assert!(!app.pasted(&target, "late clipboard"));
        assert!(!app.busy(), "editing never submits printer administration");
    }

    #[test]
    fn printing_ui_reads_real_service_renders_inspects_and_cancels_exact_job() {
        let fixture = fixture::Fixture::new();
        let client = fixture.client();
        let printer = client.printer("Fixture").unwrap();
        let earlier = submit_doc(&client, &printer);
        let job = submit_doc(&client, &printer);
        let mut app = empty_app();
        app.client = client.clone();
        app.begin(Task::Refresh, "Reading");
        assert!(!app.enabled(&Target::Select("Fixture".into())));
        settle(&mut app);
        click(&mut app, Target::Select("Fixture".into()));
        settle(&mut app);
        assert!(app.enabled(&Target::Sides));
        click(&mut app, Target::Sides);
        assert_eq!(app.options.sides, "two-sided-long-edge");
        let inventory = view::inventory(&app, 256);
        assert!(inventory.nodes_complete);
        assert!(inventory.nodes.iter().any(|n| n.label.starts_with("Sides:")
            && n.interaction.enabled
            && n.sources.len() >= 4));
        let frame = keep_rendered(app.width, app.height, 1, |canvas| view::frame(canvas, &app));
        assert!(frame
            .bytes
            .as_chunks::<4>()
            .0
            .iter()
            .any(|p| *p != [0x24, 0x1c, 0x16, 0xff]));
        click(&mut app, Target::Jobs);
        let inventory = view::inventory(&app, 256);
        for id in [earlier, job] {
            assert_eq!(
                inventory
                    .nodes
                    .iter()
                    .filter(|n| n.label == format!("Cancel job {id}") && n.interaction.enabled)
                    .count(),
                1,
                "each cancellation control must identify the job it acts on"
            );
        }
        click(&mut app, Target::JobInfo("Fixture".into(), job));
        assert!(app.message.starts_with(&format!("Job {job}:")));
        click(&mut app, Target::Cancel("Fixture".into(), job));
        settle(&mut app);
        assert!(
            !client
                .jobs()
                .unwrap()
                .iter()
                .find(|j| j.id == job)
                .unwrap()
                .active
        );
        assert!(
            client
                .jobs()
                .unwrap()
                .iter()
                .find(|j| j.id == earlier)
                .unwrap()
                .active
        );
        seeddesk_atomic_file::write(fixture.root.join("gone"), b"").unwrap();
        click(&mut app, Target::Refresh);
        settle(&mut app);
        assert!(app.snapshot.printers.is_empty());
        assert!(!app.enabled(&Target::Cancel("Fixture".into(), job)));
    }
    #[test]
    fn refresh_reports_stopped_queues_and_recovers_after_spooler_unavailability() {
        const WORKER_HANG_GUARD: Duration = Duration::from_secs(120);
        let completed = |app: &mut App| {
            let deadline = Instant::now() + WORKER_HANG_GUARD;
            while app.busy() {
                app.poll();
                assert!(
                    Instant::now() < deadline,
                    "Printer Control's refresh worker never completed"
                );
                std::thread::yield_now();
            }
            // The behavioral settle interval has elapsed before the next press;
            // only worker completion above waits on host scheduling.
            app.stable_at = Instant::now();
        };
        let fixture = fixture::Fixture::new();
        let mut app = empty_app();
        app.client = fixture.client();
        app.begin(Task::Refresh, "Reading");
        completed(&mut app);
        click(&mut app, Target::Select("Fixture".into()));
        completed(&mut app);
        seeddesk_atomic_file::write(fixture.root.join("offline"), b"").unwrap();
        click(&mut app, Target::Refresh);
        completed(&mut app);
        let inventory = view::inventory(&app, 256);
        assert!(inventory.nodes_complete);
        assert!(
            inventory.nodes.iter().any(|node| {
                node.label.starts_with("Fixture — Queue stopped") && node.label.contains("offline")
            }),
            "the refreshed queue row did not report the stopped printer"
        );
        assert!(app.snapshot.printers[0].state.contains("offline"));

        let socket = fixture.root.join("cups.sock");
        let stopped = fixture.root.join("stopped.sock");
        std::fs::rename(&socket, &stopped).unwrap();
        click(&mut app, Target::Refresh);
        completed(&mut app);
        assert!(
            app.message.contains("Printing is unavailable"),
            "{}",
            app.message
        );
        assert_eq!(observed_work(&app).unwrap().state, WorkState::Failed);
        std::fs::rename(stopped, socket).unwrap();
        std::fs::remove_file(fixture.root.join("offline")).unwrap();
        click(&mut app, Target::Refresh);
        completed(&mut app);
        assert_eq!(observed_work(&app).unwrap().state, WorkState::Succeeded);
        assert_eq!(app.snapshot.printers.len(), 1);
        assert!(app.snapshot.printers[0].accepting);
        assert!(!app.snapshot.printers[0].state.contains("offline"));
        assert!(app.enabled(&Target::Select("Fixture".into())));
        assert_eq!(app.selected.as_ref().unwrap().name, "Fixture");
        assert!(app.enabled(&Target::Sides));
        // Refresh keeps the current printer's draft open. Return to the
        // list explicitly before choosing it again.
        click(&mut app, Target::Printers);
        click(&mut app, Target::Select("Fixture".into()));
        completed(&mut app);
        assert!(app.enabled(&Target::Sides));
    }

    #[test]
    fn a_refresh_press_lands_while_the_controls_settle_after_a_changed_poll() {
        // A changed 5s CUPS poll triggers a 0.5s settle that drops presses on movable controls;
        // Refresh never moves, and dropping it left users and the VM harness (polling every 5s)
        // waiting for un-admitted work.
        let mut app = empty_app();
        let send = background_channel(&mut app);
        let changed = Snapshot {
            default: Some("Changed".into()),
            ..Snapshot::default()
        };
        send.send(Ok(Answer::Snapshot(changed))).unwrap();
        assert!(app.poll());
        assert!(
            Instant::now() >= app.stable_at,
            "a background snapshot never starts a settle interval"
        );
        assert!(app.enabled(&Target::Discover));
        assert!(app.enabled(&Target::Refresh));
        hold(&mut app, &Target::Refresh);
        assert_eq!(app.pressed, Some(Target::Refresh));
    }
    #[test]
    fn a_refresh_press_held_when_a_changed_poll_lands_still_admits_the_refresh() {
        // Reverse race: a changed 5s poll arriving while Refresh is held down must still admit it;
        // dropping the held press left the VM harness stalled for 5 minutes waiting for work that
        // never ran.
        let mut app = empty_app();
        let send = background_channel(&mut app);
        let (x, y) = hold(&mut app, &Target::Refresh);
        assert_eq!(app.pressed, Some(Target::Refresh));
        let changed = Snapshot {
            default: Some("Changed".into()),
            ..Snapshot::default()
        };
        send.send(Ok(Answer::Snapshot(changed))).unwrap();
        assert!(app.poll());
        assert!(
            Instant::now() >= app.stable_at,
            "a background snapshot never starts a settle interval"
        );
        assert_eq!(
            app.pressed,
            Some(Target::Refresh),
            "the settle took a press aimed at Refresh"
        );
        app.release(x, y);
        let work = app
            .foreground_work()
            .expect("the release admits the person's refresh");
        assert_eq!(work.state, WorkState::Pending);
        assert!(
            app.message.starts_with("Reading printers"),
            "{}",
            app.message
        );
    }
    #[test]
    fn a_tab_press_held_when_a_changed_poll_lands_still_switches_the_tab() {
        let mut app = empty_app();
        let send = background_channel(&mut app);
        let (x, y) = hold(&mut app, &Target::Jobs);
        assert_eq!(app.pressed, Some(Target::Jobs));
        let changed = Snapshot {
            default: Some("Changed".into()),
            ..Snapshot::default()
        };
        send.send(Ok(Answer::Snapshot(changed))).unwrap();
        assert!(app.poll());
        app.release(x, y);
        assert!(
            matches!(app.tab, Tab::Jobs),
            "the settle took a press aimed at a tab"
        );
    }

    #[test]
    fn the_apps_own_refresh_never_takes_a_control_or_a_press_away_from_its_user() {
        let fixture = fixture::Fixture::new();
        let client = fixture.client();
        let printer = client.printer("Fixture").unwrap();
        let job = submit_doc(&client, &printer);
        let mut app = empty_app();
        app.client = client.clone();
        app.begin(Task::Refresh, "Reading");
        settle(&mut app);
        click(&mut app, Target::Jobs);
        let cancel = Target::Cancel("Fixture".into(), job);
        // The five-second timer comes due while someone is reaching for the
        // cancellation control, and is answered while they hold it down.
        app.next_refresh = Instant::now();
        app.poll();
        assert!(
            app.busy() && app.work.is_observation(),
            "the timer did not start a read"
        );
        assert!(
            app.enabled(&cancel)
                && view::inventory(&app, 256)
                    .nodes
                    .iter()
                    .any(|n| n.label == format!("Cancel job {job}")
                        && n.interaction.enabled
                        && n.interaction.supports_press),
            "a read nobody asked for must leave the controls pressable"
        );
        let (x, y) = hold(&mut app, &cancel);
        assert_eq!(app.pressed.as_ref(), Some(&cancel));
        let deadline = Instant::now() + Duration::from_secs(8);
        while app.busy() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "read deadline: {}", app.message);
            app.work.wait_for_reply(remaining);
            app.next_refresh = Instant::now();
            app.poll();
            assert_eq!(
                app.pressed.as_ref(),
                Some(&cancel),
                "an unchanged read took the held press"
            );
        }
        app.release(x, y);
        settle(&mut app);
        assert!(app.message.contains("accepted the cancellation"));
        assert!(
            !client
                .jobs()
                .unwrap()
                .iter()
                .find(|j| j.id == job)
                .unwrap()
                .active
        );
    }
    #[test]
    fn the_first_click_on_this_window_acts_although_it_is_what_focuses_it() {
        // Clicking an unfocused window delivers the press first, then focus and a same-size
        // Activated configure between press and release;
        // neither event may swallow the held press.
        for arriving in [true, false] {
            let mut app = empty_app();
            let (width, height) = (app.width, app.height);
            let (x, y) = hold(&mut app, &Target::AddTab);
            app.typing_here(arriving);
            assert_eq!(
                app.pressed.as_ref(),
                Some(&Target::AddTab),
                "the keyboard moving took the press being made"
            );
            app.resized(width, height);
            assert_eq!(
                app.pressed.as_ref(),
                Some(&Target::AddTab),
                "being activated by this very press took it away"
            );
            app.release(x, y);
            assert!(
                app.tab == Tab::Add,
                "the first click on this window did nothing"
            );
        }
    }

    #[test]
    fn a_printing_setting_the_search_finds_opens_its_tab() {
        let mut page = PrintersPage::from_app(empty_app());
        for (setting, tab) in [
            ("Add a printer", Tab::Add),
            ("Your print jobs", Tab::Jobs),
            ("Default printer", Tab::Printers),
            ("Discover driverless printers", Tab::Add),
            ("Cancel a print job", Tab::Jobs),
            ("Paper", Tab::Printers),
        ] {
            assert!(page.reveal(setting), "{setting}");
            assert_eq!(page.app_mut().tab, tab, "{setting}");
        }
        assert!(!page.reveal("CUPS"), "no tab of its own");
        assert_eq!(page.app_mut().tab, Tab::Printers);
    }
    #[test]
    fn a_configure_that_moves_the_controls_still_takes_the_press() {
        let mut app = empty_app();
        let (x, y) = hold(&mut app, &Target::AddTab);
        app.resized(app.width, app.height - 120);
        assert_eq!(
            app.pressed, None,
            "a press aimed at where a control used to be must not act"
        );
        app.release(x, y);
        assert!(app.tab == Tab::Printers);
    }

    #[test]
    fn a_discovered_printer_keeps_its_advertised_address_through_queue_submission() {
        let mut app = empty_app();
        click(&mut app, Target::AddTab);
        let address = "ipp://192.0.2.30:8631/printers/color";
        app.discovered = vec![Device {
            model: "Example Laser 100".into(),
            address: address.into(),
        }];
        let row = view::compute(&app)
            .controls
            .into_iter()
            .find(|c| c.target == Some(Target::Address(address.into())))
            .expect("a discovered printer must be selectable");
        assert_eq!(row.label, format!("Example Laser 100 — {address}"));
        assert!(view::inventory(&app, 256)
            .nodes
            .iter()
            .any(|n| n.label == row.label && n.interaction.enabled));
        click(&mut app, Target::Address(address.into()));
        assert_eq!(app.address.text(), address);
        app.name.set("Study");
        assert!(app.enabled(&Target::Add));
        let (send, receive) = std::sync::mpsc::channel();
        app.activate_using(Target::Add, |task, _| {
            assert!(matches!(task, Task::Add { name, address: submitted }
                if name == "Study" && submitted == address));
            receive
        });
        send.send(Ok(Answer::Changed("Printer added.".into())))
            .unwrap();
        app.poll();
        assert!(!app.failed);
    }

    #[test]
    fn printing_manual_fields_require_valid_addresses_and_preserve_press_identity() {
        let mut app = empty_app();
        click(&mut app, Target::AddTab);
        click(&mut app, Target::Name);
        app.key(Key::Character, PLAIN, Some("Desk"));
        app.key(Key::Tab(false), PLAIN, None);
        app.key(
            Key::Character,
            PLAIN,
            Some("ipp://localhost:8631/ipp/print"),
        );
        assert!(app.enabled(&Target::Add));
        app.address.set("ipp://user:secret@localhost/ipp/print");
        assert!(!app.enabled(&Target::Add));
        app.discovered = (0..9)
            .map(|i| Device {
                model: String::new(),
                address: format!("ipp://printer{i}/ipp/print"),
            })
            .collect();
        app.resized(700, 560);
        let layout = view::compute(&app);
        let pager_top = layout
            .controls
            .iter()
            .find(|c| c.target == Some(Target::Next))
            .unwrap()
            .area
            .y;
        assert!(layout
            .controls
            .iter()
            .filter(|c| matches!(c.target, Some(Target::Address(_))))
            .all(|c| c.area.bottom() <= pager_top));
        app.pressed = Some(Target::Select("vanished".into()));
        click(&mut app, Target::Jobs);
        assert!(!app.busy());
        assert!(!app.enabled(&Target::Next));
    }

    #[track_caller]
    fn background_answer(app: &mut App, result: Result<Answer, DeferredText>) {
        let send = background_channel(app);
        send.send(result).unwrap();
        assert!(app.poll());
        assert!(!app.busy());
    }
    #[track_caller]
    fn row_area(app: &App, target: &Target) -> Rect {
        view::compute(app)
            .controls
            .into_iter()
            .find(|c| c.target.as_ref() == Some(target))
            .unwrap()
            .area
    }
    #[test]
    fn printer_structure_waits_in_rows_gaps_pager_and_details_while_status_is_live() {
        for region in 0..4 {
            let mut app = empty_app();
            let initial = identity_snapshot(&["Alpha", "Beta"], &[("Beta", 7)]);
            app.offer_snapshot(initial.clone(), false);
            let target = Target::Select("Beta".into());
            let identity = app.control_identity(&target);
            let alpha_identity = app.control_identity(&Target::Select("Alpha".into()));
            let area = row_area(&app, &target);
            let (x, y) = match region {
                0 => (area.x + 3, area.centre_y()),
                1 => (area.x + 3, area.bottom() + 3),
                2 => {
                    let pager = row_area(&app, &Target::Next);
                    (pager.x + 3, pager.centre_y())
                }
                _ => {
                    app.show_printer(initial.printers[1].clone());
                    (400, 400)
                }
            };
            app.pointer_moved(f64::from(x), f64::from(y));
            let mut latest = identity_snapshot(&["New", "Beta"], &[("Beta", 7)]);
            latest.printers[1].state = "Printing now".into();
            latest.jobs[0].completed_sheets = Some(3);
            background_answer(&mut app, Ok(Answer::Snapshot(latest.clone())));
            assert_eq!(app.snapshot.printers[0].name, "Alpha");
            assert_eq!(app.snapshot.printers[0].state, "Unavailable");
            assert!(!app.enabled(&Target::Select("Alpha".into())));
            assert_eq!(app.snapshot.printers[1].state, "Printing now");
            assert_eq!(app.snapshot.jobs[0].completed_sheets, Some(3));
            assert_eq!(app.control_identity(&target), identity);
            assert!(Instant::now() >= app.stable_at);
            if region < 3 {
                assert_eq!(row_area(&app, &target), area);
            }
            latest.printers.insert(0, initial.printers[0].clone());
            background_answer(&mut app, Ok(Answer::Snapshot(latest.clone())));
            assert!(
                !app.enabled(&Target::Select("Alpha".into())),
                "a vanished occurrence stays unavailable until adoption"
            );
            app.pointer_left();
            assert_eq!(app.snapshot, latest);
            assert!(app.enabled(&Target::Select("Alpha".into())));
            assert_ne!(
                app.control_identity(&Target::Select("Alpha".into())),
                alpha_identity
            );
        }
    }
    #[test]
    fn a_held_printer_action_resolves_its_identity_and_never_a_reappeared_occurrence() {
        for removed in [false, true] {
            let mut app = empty_app();
            app.tab = Tab::Jobs;
            app.offer_snapshot(
                identity_snapshot(&["Alpha"], &[("Alpha", 7), ("Alpha", 9)]),
                false,
            );
            let target = Target::JobInfo("Alpha".into(), 7);
            let area = row_area(&app, &target);
            let (x, y) = (f64::from(area.x + 3), f64::from(area.centre_y()));
            app.pointer_moved(x, y);
            app.press(x, y);
            let next = identity_snapshot(
                &["Alpha"],
                if removed {
                    &[("Alpha", 9)]
                } else {
                    &[("Alpha", 9), ("Alpha", 7)]
                },
            );
            background_answer(&mut app, Ok(Answer::Snapshot(next)));
            if removed {
                background_answer(
                    &mut app,
                    Ok(Answer::Snapshot(identity_snapshot(
                        &["Alpha"],
                        &[("Alpha", 9), ("Alpha", 7)],
                    ))),
                );
            }
            assert_eq!(row_area(&app, &target), area);
            assert_eq!(app.pressed, Some(target.clone()));
            app.release(x, y);
            assert_eq!(app.selected_job.is_some(), !removed);
            assert!(app.stable.pending().is_some());
            app.pointer_left();
            assert_eq!(app.snapshot.jobs[0].id, 9);
        }
    }
    #[test]
    fn explicit_navigation_adopts_pending_structure_and_read_failure_discards_it() {
        for target in [
            Target::Jobs,
            Target::Printers,
            Target::AddTab,
            Target::Next,
            Target::Previous,
            Target::Refresh,
        ] {
            let mut app = empty_app();
            app.offer_snapshot(identity_snapshot(&["Alpha"], &[]), false);
            app.pointer_moved(400.0, 400.0);
            background_answer(
                &mut app,
                Ok(Answer::Snapshot(identity_snapshot(&["Beta"], &[]))),
            );
            let _ = activate_channel(&mut app, target);
            assert!(app.stable.pending().is_none());
            assert_eq!(app.snapshot.printers[0].name, "Beta");
        }
        let mut app = empty_app();
        app.offer_snapshot(identity_snapshot(&["Alpha"], &[]), false);
        app.pointer_moved(400.0, 400.0);
        background_answer(
            &mut app,
            Ok(Answer::Snapshot(identity_snapshot(&["Beta"], &[]))),
        );
        background_answer(&mut app, Err("CUPS unavailable".into()));
        let since = app.read_failure_since;
        assert!(app.stable.pending().is_none());
        assert!(app.message.contains("since"));
        assert!(app.message.contains("CUPS unavailable"));
        background_answer(&mut app, Err("Still unavailable".into()));
        assert_eq!(app.read_failure_since, since);
        app.pointer_left();
        assert_eq!(app.snapshot.printers[0].name, "Alpha");
        assert!(!app.enabled(&Target::Select("Alpha".into())));
    }
    #[test]
    fn selection_answers_superseded_by_navigation_finish_without_changing_the_new_page() {
        for target in [
            Target::Jobs,
            Target::AddTab,
            Target::Printers,
            Target::Refresh,
        ] {
            for failure in 0..3 {
                let mut app = empty_app();
                app.offer_snapshot(identity_snapshot(&["Alpha"], &[("Alpha", 7)]), false);
                let send = begin_channel(&mut app, Task::Select("Alpha".into()), "Reading");
                let _ = activate_channel(&mut app, target.clone());
                if target == Target::Printers {
                    app.activate(Target::Jobs);
                    app.activate(Target::Printers);
                }
                app.page = 2;
                app.message = "New page's status".into();
                app.failed = false;
                let stable = app.stable_at;
                let options = app.options.clone();
                let copies = app.copies.text().to_owned();
                match failure {
                    0 => send
                        .send(Ok(Answer::Printer(
                            identity_snapshot(&["Alpha"], &[]).printers.remove(0),
                        )))
                        .unwrap(),
                    1 => send.send(Err("old selection failed".into())).unwrap(),
                    _ => drop(send),
                }
                assert!(app.poll());
                assert!(!app.busy());
                assert!(app.selected.is_none());
                assert_eq!(app.page, 2);
                assert_eq!(app.message, "New page's status");
                assert!(!app.failed);
                assert_eq!(app.options, options);
                assert_eq!(app.copies.text(), copies);
                assert_eq!(app.stable_at, stable);
                assert!(has_control(&app, &Target::Next));
            }
        }
    }
    fn draft_app() -> App {
        let mut app = empty_app();
        let mut snapshot = identity_snapshot(&["Alpha"], &[]);
        snapshot.printers[0].max_copies = 9;
        app.offer_snapshot(snapshot.clone(), false);
        app.show_printer(snapshot.printers.remove(0));
        app.options.copies = 3;
        app.copies.field_mut().set("0 ");
        app.field = Target::Copies;
        app
    }
    #[test]
    fn printer_read_errors_refresh_and_same_queue_selection_keep_unfinished_drafts() {
        let mut app = draft_app();
        let options = app.options.clone();
        background_answer(&mut app, Err("No connection".into()));
        assert_eq!(app.selected.as_ref().unwrap().name, "Alpha");
        assert_eq!(app.options, options);
        assert_eq!(app.copies.text(), "0 ");
        assert_eq!(app.field, Target::Copies);
        let send = activate_channel(&mut app, Target::Refresh);
        assert_eq!(app.copies.text(), "0 ");
        send.send(Err("Refresh failed".into())).unwrap();
        app.poll();
        assert!(app.snapshot.printers.is_empty());
        assert_eq!(app.copies.text(), "0 ");
        assert_eq!(app.options, options);
        let fresh = identity_snapshot(&["Alpha"], &[]);
        background_answer(&mut app, Ok(Answer::Snapshot(fresh.clone())));
        app.stable_at = Instant::now();
        let send = activate_channel(&mut app, Target::Select("Alpha".into()));
        send.send(Ok(Answer::Printer(fresh.printers[0].clone())))
            .unwrap();
        app.poll();
        assert_eq!(app.options, options);
        assert_eq!(app.copies.text(), "0 ");
        assert_eq!(app.field, Target::Copies);
    }
    #[test]
    fn a_failed_read_revokes_authority_without_claiming_the_selected_printer_vanished() {
        let mut app = draft_app();
        app.zone = seeddesk_app_services::localtime::TimeZone::fixed(7200);
        app.read_failure_since = Some(1_700_000_000);
        app.pointer_moved(400.0, 200.0);
        let before = app.selected.clone().unwrap();
        background_answer(&mut app, Err("Temporary read refusal".into()));
        assert!(!app.enabled(&Target::Save));
        assert_eq!(app.selected.as_ref().unwrap().state, before.state);
        assert_eq!(app.selected.as_ref().unwrap().accepting, before.accepting);
        assert!(app.missing_queues.is_empty() && app.missing_jobs.is_empty());
        let time = seeddesk_app_services::localtime::format(1_700_000_000, &app.zone);
        assert_eq!(
            app.message,
            format!("Could not read the printers since {time}: The printers could not be read. Temporary read refusal")
        );
        let mut fresh = identity_snapshot(&["Alpha"], &[]);
        fresh.printers[0].max_copies = 9;
        fresh.printers[0].state = "Printing now".into();
        background_answer(&mut app, Ok(Answer::Snapshot(fresh)));
        assert!(app.enabled(&Target::Save));
        assert_eq!(app.selected.as_ref().unwrap().state, "Printing now");
        assert!(app.selected.as_ref().unwrap().accepting);
        assert!(!app.message.contains("not accepting"));
        assert_eq!(app.copies.text(), "0 ");
    }
    #[test]
    fn preferences_keep_the_existing_uncertain_warning_and_clean_retry_punctuation() {
        for reason in [service::UNCONFIRMED_PREFERENCES, "Permission denied."] {
            let mut app = draft_app();
            let send = activate_channel(&mut app, Target::Save);
            let failure = if reason == service::UNCONFIRMED_PREFERENCES {
                crate::service_locale::deferred(service::UNCONFIRMED_PREFERENCES, &[])
            } else {
                reason.into()
            };
            send.send(Err(failure)).unwrap();
            app.poll();
            assert!(!app.message.contains(".."));
            if reason == service::UNCONFIRMED_PREFERENCES {
                assert_eq!(app.message, reason);
                assert!(!app.message.contains("try again"));
            } else {
                assert!(app
                    .message
                    .contains("The printing operation failed. They are still shown here"));
            }
        }
    }
    #[test]
    fn foreground_refresh_keeps_pointer_protection_and_default_values_live() {
        let mut app = empty_app();
        let original = identity_snapshot(&["Alpha", "Beta"], &[]);
        app.offer_snapshot(original.clone(), false);
        app.pointer_moved(400.0, 150.0);
        let area = row_area(&app, &Target::Select("Alpha".into()));
        let send = begin_channel(&mut app, Task::Refresh, "Reading");
        send.send(Ok(Answer::Snapshot(original))).unwrap();
        app.poll();
        let mut latest = identity_snapshot(&["Beta", "Alpha"], &[]);
        latest.default = Some("Beta".into());
        background_answer(&mut app, Ok(Answer::Snapshot(latest.clone())));
        assert_eq!(app.snapshot.printers[0].name, "Alpha");
        assert_eq!(row_area(&app, &Target::Select("Alpha".into())), area);
        assert_eq!(app.snapshot.default.as_deref(), Some("Beta"));
        app.pointer_left();
        assert_eq!(app.snapshot, latest);
    }
    #[test]
    fn wheel_paging_supersedes_pending_printer_structure() {
        let mut app = empty_app();
        app.height = 400;
        let names = (0..12).map(|i| format!("Printer{i}")).collect::<Vec<_>>();
        let forward = names.iter().map(String::as_str).collect::<Vec<_>>();
        let backward = forward.iter().rev().copied().collect::<Vec<_>>();
        app.offer_snapshot(identity_snapshot(&forward, &[]), false);
        app.pointer_moved(400.0, 150.0);
        background_answer(
            &mut app,
            Ok(Answer::Snapshot(identity_snapshot(&backward, &[]))),
        );
        assert!(app.stable.pending().is_some());
        app.scroll_by(1);
        assert!(app.stable.pending().is_none());
        assert_eq!(app.page, 1);
        assert_eq!(app.snapshot.printers[0].name, "Printer11");
    }
    #[test]
    fn failed_preferences_keep_the_draft_and_retry_exactly_the_current_options() {
        for default in [false, true] {
            for disconnected in [false, true] {
                let mut app = draft_app();
                app.copies.field_mut().set("3");
                let target = if default {
                    Target::Default
                } else {
                    Target::Save
                };
                let send = activate_channel(&mut app, target.clone());
                let options = app.options.clone();
                let copies = app.copies.text().to_owned();
                if disconnected {
                    drop(send);
                } else {
                    send.send(Err("disk full".into())).unwrap();
                }
                app.poll();
                assert!(app.selected.is_some());
                if disconnected {
                    assert_eq!(app.message, service::UNCONFIRMED_PREFERENCES);
                } else {
                    assert!(app.message.contains("were not saved"));
                }
                let failure = app.message.clone();
                background_answer(
                    &mut app,
                    Ok(Answer::Snapshot(identity_snapshot(&["Alpha"], &[]))),
                );
                assert_eq!(app.message, failure);
                assert!(app.failed);
                assert_eq!(app.options, options);
                assert_eq!(app.copies.text(), copies);
                app.stable_at = Instant::now();
                let (_, receive) = std::sync::mpsc::channel();
                app.activate_using(target, |task, _| {
                    match task {
                        Task::Preferences {
                            options: sent,
                            default: sent_default,
                            ..
                        } => {
                            assert_eq!(sent, options);
                            assert_eq!(sent_default, default);
                        }
                        _ => panic!("wrong retry"),
                    }
                    receive
                });
                assert!(app.preference_failure.is_none());
                assert!(app.selected.is_some());
            }
        }
    }

    #[test]
    fn a_vanished_selected_printer_keeps_disabled_detail_until_structure_adoption() {
        let mut app = draft_app();
        let detail = row_area(&app, &Target::Save);
        app.pointer_moved(400.0, 400.0);
        background_answer(&mut app, Ok(Answer::Snapshot(Snapshot::default())));
        assert_eq!(app.selected.as_ref().unwrap().state, "Unavailable");
        assert_eq!(row_area(&app, &Target::Save), detail);
        assert!(!app.enabled(&Target::Save));
        assert_eq!(app.copies.text(), "0 ");
        app.activate_using(Target::Save, |_, _| {
            panic!("a vanished queue admitted a save")
        });
        assert!(!app.busy());
        let inventory = view::inventory(&app, 256);
        assert!(inventory
            .nodes
            .iter()
            .any(|node| node.label == "Save my preferences" && !node.interaction.supports_press));
        app.pointer_left();
        assert!(app.selected.is_none());
    }

    fn controlled_work_app() -> App {
        let mut app = empty_app();
        // This real page disables timer refresh. These channel schedules
        // exercise service ownership, independent of elapsed host time.
        app.activate(Target::AddTab);
        app
    }

    fn observed_work(app: &App) -> Option<WorkSnapshot> {
        let inventory = view::inventory(app, 128);
        let root = inventory
            .nodes
            .iter()
            .find(|node| node.control_id.as_deref() == Some("printers-page"))
            .unwrap();
        assert_eq!(root.role, "page");
        assert_eq!(root.parent, None);
        let Some(seeddesk_app_ui::inventory::Value::Scope {
            complete: true,
            modal: None,
            work,
        }) = &root.value
        else {
            panic!("the owned root publishes a complete foreground-work observation");
        };
        work.clone()
    }

    #[test]
    fn foreground_work_completes_only_after_its_reply_changes_the_actual_app() {
        let mut app = controlled_work_app();
        assert_eq!(observed_work(&app), None);
        let send = begin_channel(&mut app, Task::Discover, "Discovering");
        let pending = observed_work(&app).unwrap();
        assert_eq!(pending.identity, "1");
        assert_eq!(pending.state, WorkState::Pending);
        app.poll();
        assert_eq!(observed_work(&app), Some(pending.clone()));
        assert!(app.discovered.is_empty());
        let device = Device {
            model: "Owned printer".into(),
            address: "ipp://localhost/print".into(),
        };
        assert!(send
            .send(Ok(Answer::Discovery(vec![device.clone()])))
            .is_ok());
        assert_eq!(
            observed_work(&app),
            Some(pending.clone()),
            "a queued reply is not UI acceptance"
        );
        assert!(app.discovered.is_empty());
        app.poll();
        assert_eq!(app.discovered, vec![device]);
        assert_eq!(
            observed_work(&app),
            Some(WorkSnapshot {
                identity: pending.identity,
                state: WorkState::Succeeded,
            })
        );
        assert!(!app.busy());
    }

    #[test]
    fn foreground_admission_discards_the_old_background_reply_and_owns_its_new_channel() {
        let mut app = controlled_work_app();
        let old_send = background_channel(&mut app);
        assert_eq!(observed_work(&app), None);
        assert!(app.busy() && app.work.is_observation());
        let send = begin_channel(&mut app, Task::Refresh, "Foreground");
        let pending = observed_work(&app).unwrap();
        assert_eq!(pending.state, WorkState::Pending);
        assert!(old_send
            .send(Ok(Answer::Changed("stale background".into())))
            .is_err());
        app.poll();
        assert_eq!(app.message, "Foreground");
        assert_eq!(observed_work(&app), Some(pending.clone()));
        assert!(send.send(Ok(Answer::Snapshot(Snapshot::default()))).is_ok());
        app.poll();
        assert!(app.message.starts_with("No configured printers."));
        let completed = observed_work(&app).unwrap();
        assert_eq!(completed.identity, pending.identity);
        assert_eq!(completed.state, WorkState::Succeeded);
    }

    #[test]
    fn background_completion_never_mints_or_replaces_a_foreground_work_receipt() {
        let mut app = controlled_work_app();
        let send = begin_channel(&mut app, Task::Refresh, "Foreground");
        assert!(send.send(Ok(Answer::Snapshot(Snapshot::default()))).is_ok());
        app.poll();
        let completed = observed_work(&app).unwrap();
        let send = background_channel(&mut app);
        assert_eq!(observed_work(&app), Some(completed.clone()));
        assert!(send.send(Ok(Answer::Snapshot(Snapshot::default()))).is_ok());
        app.poll();
        assert_eq!(observed_work(&app), Some(completed.clone()));
        let _send = begin_channel(&mut app, Task::Discover, "Next foreground");
        let next = observed_work(&app).unwrap();
        assert_eq!(
            next.identity.parse::<u64>().unwrap(),
            completed.identity.parse::<u64>().unwrap() + 1
        );
        assert_eq!(next.state, WorkState::Pending);
        app.poll();
        assert_eq!(observed_work(&app), Some(next));
    }

    #[test]
    fn failed_or_disconnected_foreground_workers_never_publish_success() {
        for disconnected in [false, true] {
            let mut app = controlled_work_app();
            let send = begin_channel(&mut app, Task::Refresh, "Foreground");
            let pending = observed_work(&app).unwrap();
            if !disconnected {
                assert!(send.send(Err("service refused".into())).is_ok());
            }
            drop(send);
            app.poll();
            assert!(app.failed && !app.busy());
            let failed = observed_work(&app).unwrap();
            assert_eq!(failed.identity, pending.identity);
            assert_eq!(failed.state, WorkState::Failed);
            let expected = if disconnected {
                "The printing operation ended without a result. Refresh to check its state."
            } else {
                "service refused"
            };
            assert_eq!(app.message, expected);
            app.poll();
            assert_eq!(observed_work(&app), Some(failed));
        }
    }

    #[test]
    fn busy_foreground_work_cannot_be_replaced_by_another_admission() {
        let mut app = controlled_work_app();
        let send = begin_channel(&mut app, Task::Refresh, "First");
        let pending = observed_work(&app).unwrap();
        app.begin_using(Task::Discover, "Second", |_, _| {
            panic!("the refused task must not start")
        });
        assert_eq!(app.message, "First");
        assert_eq!(observed_work(&app), Some(pending.clone()));
        assert!(send.send(Ok(Answer::Snapshot(Snapshot::default()))).is_ok());
        app.poll();
        let completed = observed_work(&app).unwrap();
        assert_eq!(completed.identity, pending.identity);
        assert_eq!(completed.state, WorkState::Succeeded);
    }

    fn identity_snapshot(names: &[&str], jobs: &[(&str, u32)]) -> Snapshot {
        Snapshot {
            printers: names
                .iter()
                .map(|name| Printer {
                    name: (*name).into(),
                    state: "Idle".into(),
                    accepting: true,
                    max_copies: 1,
                    defaults: Options {
                        copies: 1,
                        ..Options::default()
                    },
                    ..Default::default()
                })
                .collect(),
            jobs: jobs
                .iter()
                .map(|(destination, id)| seeddesk_printing::Job {
                    name: String::new(),
                    id: *id,
                    destination: (*destination).into(),
                    state: "Pending".into(),
                    state_presentation: None,
                    completed_sheets: None,
                    total_sheets: None,
                    active: true,
                })
                .collect(),
            default: None,
        }
    }

    fn accept_identity_snapshot(app: &mut App, snapshot: Snapshot) {
        app.activate(Target::AddTab);
        let send = begin_channel(app, Task::Refresh, "Controlled refresh");
        let identities = app.control_identities.current.clone();
        assert!(send.send(Ok(Answer::Snapshot(snapshot))).is_ok());
        let _ = view::inventory(app, 128);
        assert_eq!(app.control_identities.current, identities);
        app.poll();
        assert!(!app.busy());
    }

    #[test]
    fn all_current_jobs_keep_controls_and_commands_beyond_one_provider_page() {
        let mut app = controlled_work_app();
        let jobs: Vec<_> = (1..=140).map(|id| ("Alpha", id)).collect();
        accept_identity_snapshot(&mut app, identity_snapshot(&["Alpha"], &jobs));
        for id in 1..=140 {
            assert!(app
                .control_identity(&Target::Cancel("Alpha".into(), id))
                .is_some());
            assert!(app
                .control_identity(&Target::Hold("Alpha".into(), id))
                .is_some());
            assert!(app
                .control_identity(&Target::Release("Alpha".into(), id))
                .is_some());
        }
        let original = command_action(&app, "Cancel job 140 on Alpha");
        app.snapshot.jobs.reverse();
        assert_eq!(command_action(&app, "Cancel job 140 on Alpha"), original);

        accept_identity_snapshot(&mut app, identity_snapshot(&["Alpha"], &[]));
        accept_identity_snapshot(&mut app, identity_snapshot(&["Alpha"], &jobs));
        let replacement = command_action(&app, "Cancel job 140 on Alpha");
        assert_ne!(
            replacement, original,
            "an observed removal retires the old command"
        );
        assert!(!app.run_table_command(original));
        assert!(!app.busy(), "a stale command starts no provider work");
    }

    #[track_caller]
    fn observed_control(app: &App, target: &Target) -> seeddesk_app_ui::inventory::Node {
        let area = row_area(app, target);
        let inventory = view::inventory(app, 128);
        let mut nodes = inventory.nodes.into_iter().filter(|node| {
            node.role == "button" && seeddesk_app_ui::inventory_is_rect!(node, area)
        });
        let node = nodes.next().unwrap();
        assert!(nodes.next().is_none());
        node
    }

    #[test]
    fn accepted_queue_and_job_identities_survive_status_reorder_and_inventory_reads() {
        let mut app = controlled_work_app();
        let snapshot = identity_snapshot(&["Alpha", "Beta"], &[("Alpha", 7), ("Beta", 7)]);
        accept_identity_snapshot(&mut app, snapshot.clone());
        app.activate(Target::Printers);
        let alpha = observed_control(&app, &Target::Select("Alpha".into()));
        let beta = observed_control(&app, &Target::Select("Beta".into()));
        assert!(alpha.control_id.is_some());
        assert_ne!(alpha.control_id, beta.control_id);
        app.activate(Target::Jobs);
        let job = observed_control(&app, &Target::JobInfo("Alpha".into(), 7));
        let cancel = observed_control(&app, &Target::Cancel("Alpha".into(), 7));
        let other = observed_control(&app, &Target::Cancel("Beta".into(), 7));
        assert!(job.control_id.is_some());
        assert_ne!(job.control_id, cancel.control_id);
        assert_ne!(cancel.control_id, other.control_id);
        let next = app.control_identities.next;
        let _ = view::inventory(&app, 128);
        assert_eq!(app.control_identities.next, next);

        let mut changed = snapshot;
        changed.printers[0].state = "Stopped".into();
        changed.printers.reverse();
        changed.jobs[0].state = "Processing".into();
        changed.jobs[0].completed_sheets = Some(2);
        changed.jobs.reverse();
        accept_identity_snapshot(&mut app, changed);
        app.activate(Target::Printers);
        let current = observed_control(&app, &Target::Select("Alpha".into()));
        assert_ne!(current.label, alpha.label);
        assert_eq!(current.control_id, alpha.control_id);
        app.activate(Target::Jobs);
        let current = observed_control(&app, &Target::JobInfo("Alpha".into(), 7));
        assert_ne!(current.label, job.label);
        assert_eq!(current.control_id, job.control_id);
        let current = observed_control(&app, &Target::Cancel("Alpha".into(), 7));
        assert_eq!(current.control_id, cancel.control_id);
        assert_eq!(app.control_identities.next, next);
    }

    #[test]
    fn accepted_removal_retires_queue_and_job_controls_before_same_key_reappears() {
        let mut app = controlled_work_app();
        let full = identity_snapshot(&["Alpha", "Beta"], &[("Alpha", 7), ("Beta", 7)]);
        accept_identity_snapshot(&mut app, full.clone());
        let alpha = Target::Select("Alpha".into());
        let alpha_job = Target::Cancel("Alpha".into(), 7);
        let beta_job = Target::Cancel("Beta".into(), 7);
        let queue = app.control_identity(&alpha).unwrap();
        let job = app.control_identity(&alpha_job).unwrap();
        let other = app.control_identity(&beta_job);
        let removed = identity_snapshot(&["Beta"], &[("Beta", 7)]);
        accept_identity_snapshot(&mut app, removed);
        assert_eq!(app.control_identity(&alpha), None);
        assert_eq!(app.control_identity(&alpha_job), None);
        accept_identity_snapshot(&mut app, full);
        app.activate(Target::Printers);
        let current = observed_control(&app, &Target::Select("Alpha".into()));
        assert_ne!(current.control_id, Some(queue));
        assert!(current.control_id.is_some());
        app.activate(Target::Jobs);
        let current = observed_control(&app, &Target::Cancel("Alpha".into(), 7));
        assert_ne!(current.control_id, Some(job));
        assert!(current.control_id.is_some());
        let current = observed_control(&app, &Target::Cancel("Beta".into(), 7));
        assert_eq!(current.control_id, other);
    }

    #[test]
    fn a_failed_read_keeps_the_identities_of_the_controls_it_could_not_see() {
        // Transient 5s read failures must keep existing control identities rather than clearing or
        // renumbering them;
        // renumbering left callers holding a prior reference waiting out their whole timeout
        // budget.
        let mut app = controlled_work_app();
        let alpha = Target::Select("Alpha".into());
        let alpha_job = Target::Cancel("Alpha".into(), 7);
        let present = identity_snapshot(&["Alpha"], &[("Alpha", 7)]);
        accept_identity_snapshot(&mut app, present.clone());
        let queue = app.control_identity(&alpha).unwrap();
        let job = app.control_identity(&alpha_job).unwrap();
        let send = background_channel(&mut app);
        assert!(send.send(Err("service refused".into())).is_ok());
        app.poll();
        assert!(app.failed && app.read_failed);
        assert_eq!(app.snapshot.printers.len(), 1);
        assert_eq!(app.snapshot.printers[0].name, "Alpha");
        assert_eq!(app.snapshot.printers[0].state, "Idle");
        assert_eq!(app.snapshot.jobs.len(), 1);
        assert_eq!(app.snapshot.jobs[0].state, "Pending");
        assert!(!app.enabled(&alpha));
        assert!(!app.enabled(&alpha_job));
        assert!(app.message.contains("Could not read the printers since"));
        assert_eq!(app.control_identity(&alpha), Some(queue.clone()));
        assert_eq!(app.control_identity(&alpha_job), Some(job.clone()));
        app.activate(Target::Printers);
        let unavailable = observed_control(&app, &alpha);
        assert_eq!(unavailable.control_id, Some(queue.clone()));
        assert!(!unavailable.interaction.enabled);
        assert!(!unavailable.interaction.supports_press);
        app.activate(Target::Jobs);
        let unavailable = observed_control(&app, &alpha_job);
        assert_eq!(unavailable.control_id, Some(job.clone()));
        assert!(!unavailable.interaction.enabled);
        assert!(!unavailable.interaction.supports_press);
        accept_identity_snapshot(&mut app, present);
        app.activate(Target::Printers);
        let current = observed_control(&app, &alpha);
        assert_eq!(current.control_id, Some(queue));
        app.activate(Target::Jobs);
        let current = observed_control(&app, &alpha_job);
        assert_eq!(current.control_id, Some(job));
    }

    #[test]
    fn duplicate_invalid_oversized_and_exhausted_keys_never_publish_reused_control_ids() {
        let mut app = controlled_work_app();
        let alpha = Target::Select("Alpha".into());
        let beta = Target::Select("Beta".into());
        let initial = identity_snapshot(&["Alpha"], &[("Alpha", 7)]);
        accept_identity_snapshot(&mut app, initial.clone());
        let original = app.control_identity(&alpha).unwrap();
        accept_identity_snapshot(
            &mut app,
            identity_snapshot(
                &["Alpha", "Alpha", "bad\nname"],
                &[("Alpha", 7), ("Alpha", 7)],
            ),
        );
        assert_eq!(app.control_identity(&Target::Select("Alpha".into())), None);
        assert_eq!(
            app.control_identity(&Target::Select("bad\nname".into())),
            None
        );
        app.activate(Target::Jobs);
        let inventory = view::inventory(&app, 128);
        let cancels: Vec<_> = inventory
            .nodes
            .iter()
            .filter(|node| node.label == "Cancel job 7")
            .collect();
        assert_eq!(cancels.len(), 2);
        assert!(cancels.iter().all(|node| node.control_id.is_none()));
        accept_identity_snapshot(&mut app, initial);
        let renewed = app.control_identity(&alpha).unwrap();
        assert_ne!(original, renewed);
        app.control_identities.next = u64::MAX;
        let another = identity_snapshot(&["Alpha", "Beta"], &[]);
        accept_identity_snapshot(&mut app, another);
        assert_eq!(app.control_identity(&alpha), Some(renewed));
        assert_eq!(app.control_identity(&beta), None);
        let oversized = vec!["Alpha"; seeddesk_printing::MAX_PRINTERS + 1];
        accept_identity_snapshot(&mut app, identity_snapshot(&oversized, &[]));
        assert!(app.control_identities.current.is_empty());
        assert_eq!(app.control_identities.next, u64::MAX);
    }
    #[test]
    fn german_printer_form_and_retained_result_preserve_drafts_and_action_ids() {
        use seeddesk_locale::Language;
        let raw = "Save {value} ä Printer";
        let mut app = crate::service_locale::in_language(Language::English, || {
            let mut app = empty_app();
            app.tab = Tab::Add;
            app.name.set(raw);
            app.address.set("ipps://example.invalid/{value}");
            app.message = crate::service_locale::deferred(
                "Printer {name} was removed from the system.",
                &[("name", raw)],
            );
            app
        });
        let actions: Vec<_> = app
            .command_table()
            .commands
            .iter()
            .map(|c| c.action)
            .collect();
        crate::service_locale::in_language(Language::German, || {
            app.appearance_changed();
            let layout = view::compute(&app);
            assert!(layout
                .controls
                .iter()
                .any(|control| control.label == "Systemdrucker hinzufügen"));
            assert_eq!(app.name.text().as_bytes(), raw.as_bytes());
            assert_eq!(app.address.text(), "ipps://example.invalid/{value}");
            assert_eq!(
                app.message.as_str(),
                format!("Der Drucker {raw} wurde aus dem System entfernt.")
            );
            assert_eq!(
                app.command_table()
                    .commands
                    .iter()
                    .map(|c| c.action)
                    .collect::<Vec<_>>(),
                actions
            );
            keep_rendered(app.width, app.height, 1, |canvas| view::frame(canvas, &app));
        });
    }
    #[test]
    fn german_printer_state_refresh_keeps_legacy_provider_state_opaque() {
        use seeddesk_locale::Language;
        let printer = Printer {
            name: "Save {value} ä".into(),
            state: "Ready".into(),
            state_presentation: Some(seeddesk_printing::StatePresentation {
                base: seeddesk_printing::StateBase::Ready,
                reason: None,
            }),
            accepting: true,
            ..Default::default()
        };
        let mut app = crate::service_locale::in_language(Language::English, || {
            let mut app = empty_app();
            app.message = printer_message(&printer);
            app.selected = Some(printer.clone());
            app
        });
        crate::service_locale::in_language(Language::German, || {
            app.appearance_changed();
            assert_eq!(app.message.as_str(), "Bereit");
            assert_eq!(
                app.selected.as_ref().unwrap().name.as_bytes(),
                printer.name.as_bytes()
            );
            assert_eq!(app.selected.as_ref().unwrap().state, "Ready");
            let legacy = Printer {
                state: "Ready {reason} ä external".into(),
                state_presentation: None,
                ..printer.clone()
            };
            assert_eq!(
                printer_message(&legacy).as_str().as_bytes(),
                legacy.state.as_bytes()
            );
        });
    }

    fn choices_snapshot() -> Snapshot {
        let mut snapshot = identity_snapshot(&["Alpha", "Beta"], &[]);
        for printer in &mut snapshot.printers {
            printer.media = vec!["iso_a4_210x297mm".into(), "na_letter_8.5x11in".into()];
            printer.sides = vec!["one-sided".into(), "two-sided-long-edge".into()];
            printer.max_copies = 9;
            printer.defaults = Options {
                media: "iso_a4_210x297mm".into(),
                sides: "one-sided".into(),
                color: String::new(),
                copies: 1,
            };
        }
        snapshot
    }

    #[track_caller]
    fn select(app: &mut App, printer: &Printer) {
        let send = activate_channel(app, Target::Select(printer.name.clone()));
        send.send(Ok(Answer::Printer(printer.clone()))).unwrap();
        app.poll();
        assert_eq!(app.selected.as_ref().unwrap().name, printer.name);
        app.stable_at = Instant::now();
    }

    fn untouched_copies(printer: &Printer) -> String {
        copies_field(printer.defaults.copies, printer)
            .text()
            .to_owned()
    }

    #[test]
    fn each_queue_keeps_its_unsaved_choices_across_tabs_and_other_queues() {
        let mut app = empty_app();
        let snapshot = choices_snapshot();
        app.offer_snapshot(snapshot.clone(), false);
        let (alpha, beta) = (&snapshot.printers[0], &snapshot.printers[1]);
        select(&mut app, alpha);
        app.activate(Target::Media);
        app.activate(Target::Sides);
        app.field = Target::Copies;
        app.copies.field_mut().set("0 ");
        let edited = app.options.clone();
        assert_ne!(edited, alpha.defaults);
        for tab in [Target::Jobs, Target::AddTab, Target::Printers] {
            app.activate(tab);
            assert!(app.selected.is_none());
            assert!(app.has_draft("Alpha"));
        }
        select(&mut app, alpha);
        assert_eq!(app.options, edited);
        assert_eq!(app.copies.text(), "0 ", "typed copies are kept as typed");
        assert_eq!(app.field, Target::Copies);
        assert!(!app.failed, "this window's own choices need no warning");
        select(&mut app, beta);
        assert_eq!(app.options, beta.defaults);
        assert_eq!(app.copies.text(), untouched_copies(beta));
        app.activate(Target::Media);
        let beta_edited = app.options.clone();
        select(&mut app, alpha);
        assert_eq!(app.options, edited);
        assert_eq!(app.copies.text(), "0 ");
        assert!(app.has_draft("Beta"));
        let layout = view::compute(&app);
        assert!(layout
            .controls
            .iter()
            .all(|c| !c.label.contains("Unsaved changes")));
        app.activate(Target::Printers);
        let rows: Vec<_> = view::compute(&app)
            .controls
            .into_iter()
            .filter(|c| matches!(c.target, Some(Target::Select(_))))
            .map(|c| c.label)
            .collect();
        assert!(rows.iter().all(|row| row.ends_with(" · Unsaved changes")));
        select(&mut app, beta);
        assert_eq!(app.options, beta_edited);
        app.activate(Target::Media);
        assert_eq!(app.options, beta.defaults);
        app.activate(Target::Printers);
        assert!(!app.has_draft("Beta"));
        assert!(app.has_draft("Alpha"));
    }

    #[test]
    fn a_save_outcome_belongs_to_the_queue_and_choices_it_sent() {
        let mut app = empty_app();
        let snapshot = choices_snapshot();
        app.offer_snapshot(snapshot.clone(), false);
        let alpha = &snapshot.printers[0];
        select(&mut app, alpha);
        app.activate(Target::Media);
        let send = activate_channel(&mut app, Target::Save);
        let sent = app.options.clone();
        app.activate(Target::Jobs);
        send.send(Err("disk full".into())).unwrap();
        app.poll();
        assert!(app.selected.is_none());
        assert!(app.has_draft("Alpha"));
        app.activate(Target::Printers);
        select(&mut app, alpha);
        assert_eq!(app.options, sent);
        assert!(app.message.contains("were not saved"));
        assert!(app.failed);
        let (send, receive) = std::sync::mpsc::channel();
        app.activate_using(Target::Save, |task, _| {
            match task {
                Task::Preferences { options, .. } => assert_eq!(options, sent),
                _ => panic!("wrong retry"),
            }
            receive
        });
        app.activate(Target::Jobs);
        send.send(Ok(Answer::Changed(
            "Your print preferences were saved.".into(),
        )))
        .unwrap();
        app.poll();
        assert!(!app.has_draft("Alpha"), "what was sent is saved");
        assert!(app.kept().is_empty());
    }

    #[test]
    fn choices_for_a_queue_that_went_away_are_kept_and_return_only_with_a_warning() {
        for forget in [false, true] {
            let mut app = empty_app();
            let snapshot = choices_snapshot();
            app.offer_snapshot(snapshot.clone(), false);
            let alpha = &snapshot.printers[0];
            select(&mut app, alpha);
            app.activate(Target::Media);
            let edited = app.options.clone();
            let mut gone = snapshot.clone();
            gone.printers.remove(0);
            background_answer(&mut app, Ok(Answer::Snapshot(gone)));
            assert!(app.selected.is_none());
            assert_eq!(app.missing_drafts(), Some(vec!["Alpha".to_owned()]));
            assert!(app.message.contains("no longer lists: Alpha"));
            app.stable_at = Instant::now();
            assert!(app.enabled(&Target::ForgetMissing));
            assert!(has_control(&app, &Target::ForgetMissing));
            if forget {
                app.activate(Target::ForgetMissing);
                assert!(app.missing_drafts().is_none());
                assert!(app.kept().is_empty());
                assert!(!has_control(&app, &Target::ForgetMissing));
                continue;
            }
            background_answer(&mut app, Ok(Answer::Snapshot(snapshot.clone())));
            assert!(app.missing_drafts().is_none());
            select(&mut app, alpha);
            assert_eq!(app.options, edited);
            assert!(app.failed);
            assert!(app.message.contains("kept from earlier"));
            assert!(!app.busy());
        }
    }

    fn kept_app(place: &std::path::Path) -> App {
        let mut app = empty_app();
        app.keeper = Keeper::held_for_test(Some(place.to_owned()));
        app.keeper.look();
        app.keeper.run_held_for_test();
        app.offer_snapshot(choices_snapshot(), false);
        app.poll();
        app
    }

    #[test]
    fn a_close_keeps_one_complete_copy_that_only_the_next_window_shows_again() {
        let directory = seeddesk_app_storage::test_support::Directory::new("printer-drafts");
        let place = directory.join("printer-drafts");
        let mut app = kept_app(&place);
        assert_eq!(app.close_state(), CloseState::Kept);
        let snapshot = choices_snapshot();
        select(&mut app, &snapshot.printers[0]);
        app.activate(Target::Media);
        app.activate(Target::Printers);
        select(&mut app, &snapshot.printers[1]);
        app.field = Target::Copies;
        app.copies.field_mut().set("12");
        app.activate(Target::AddTab);
        app.name.set("Office");
        app.address.set("ipps://");
        let kept = app.kept();
        assert_eq!(kept.queues.len(), 2);
        assert_eq!(kept.queues["Beta"].copies, "12");
        assert!(kept.queues["Beta"].editing_copies);
        assert_eq!(app.close_state(), CloseState::Unsaved, "not closing yet");
        app.prepare_close();
        assert_eq!(app.close_state(), CloseState::Keeping);
        app.cancel_close();
        app.prepare_close();
        assert_eq!(
            app.run_keeper_for_test(),
            1,
            "one write however often asked"
        );
        app.poll();
        assert_eq!(app.close_state(), CloseState::Kept);
        assert!(kept_app(&place).kept().is_empty());
        drop(app);

        let mut next = kept_app(&place);
        assert_eq!(next.kept(), kept);
        assert_eq!(next.name.text(), "Office");
        assert!(next.message.contains("shown again"));
        assert!(!next.failed);
        assert_eq!(next.close_state(), CloseState::Kept, "nothing new to write");
        assert!(
            kept_app(&place).kept().is_empty(),
            "claimed by the next window"
        );
        next.name.set("Office 2");
        next.prepare_close();
        assert_eq!(next.run_keeper_for_test(), 1);
        next.poll();
        assert_eq!(next.close_state(), CloseState::Kept);
        let replaced = next.kept();
        drop(next);
        // Claims on earlier copies are released by the shared retirement
        // worker; wait for it so the next look sees the settled directory.
        seeddesk_app_storage::owned_work::finish_retirements_for_test();
        let third = kept_app(&place);
        assert_eq!(third.kept(), replaced);
        drop(third);
        seeddesk_app_storage::owned_work::finish_retirements_for_test();

        let mut fourth = kept_app(&place);
        assert_eq!(fourth.kept(), replaced, "the copy is taken in again");
        fourth.discard_drafts();
        assert_eq!(fourth.run_keeper_for_test(), 1);
        fourth.poll();
        assert!(fourth.kept().is_empty());
        assert_eq!(fourth.close_state(), CloseState::Kept);
        drop(fourth);
        seeddesk_app_storage::owned_work::finish_retirements_for_test();
        assert!(kept_app(&place).kept().is_empty());
    }

    #[test]
    fn a_copy_that_cannot_be_written_keeps_the_window_and_its_choices() {
        let directory =
            seeddesk_app_storage::test_support::Directory::new("printer-drafts-refused");
        let blocker = directory.join("blocked");
        directory.write("blocked", b"not a directory");
        let mut app = kept_app(&blocker.join("printer-drafts"));
        app.activate(Target::AddTab);
        app.name.set("Office");
        app.prepare_close();
        app.run_keeper_for_test();
        app.poll();
        assert_eq!(app.close_state(), CloseState::Unsaved);
        assert!(app.message.contains("could not be kept"));
        assert!(app.failed);
        assert_eq!(app.name.text(), "Office");
        app.cancel_close();
        assert_eq!(app.close_state(), CloseState::Unsaved);
        std::fs::remove_file(&blocker).unwrap();
        app.keep_again();
        assert_eq!(app.close_state(), CloseState::Keeping);
        app.run_keeper_for_test();
        app.poll();
        assert_eq!(app.close_state(), CloseState::Kept);
    }

    #[test]
    fn an_unreadable_copy_is_reported_kept_and_looked_for_again_on_refresh() {
        let directory =
            seeddesk_app_storage::test_support::Directory::new("printer-drafts-unreadable");
        let place = directory.join("printer-drafts");
        let mut slot = seeddesk_app_documents::document::recovery::Slot::claim(&place).unwrap();
        let future = br#"{"schema":9,"queues":{}}"#;
        slot.store(
            &seeddesk_app_documents::document::recovery::Description::now("Printers", None),
            future,
        )
        .unwrap();
        drop(slot);
        let mut app = kept_app(&place);
        assert!(app.kept().is_empty());
        assert!(app.message.contains("could not be read"));
        assert!(app.failed);
        let _send = activate_channel(&mut app, Target::Refresh);
        assert_eq!(app.run_keeper_for_test(), 1, "Refresh looks again");
        app.poll();
        assert!(app.message.contains("could not be read") || app.busy());
        drop(app);
        seeddesk_app_storage::owned_work::finish_retirements_for_test();
        let copies = seeddesk_app_documents::document::recovery::orphans(&place, 0);
        assert_eq!(copies.len(), 1, "the unreadable copy is kept");
        assert_eq!(copies[0].bytes, future);
    }

    fn occurrence(printer_id: u32) -> seeddesk_printing::QueueIdentity {
        seeddesk_printing::QueueIdentity {
            scheduler: seeddesk_printing::SchedulerIdentity {
                boot: "boot".into(),
                pid: 631,
                start: 7,
                socket_device: 1,
                socket_inode: 2,
            },
            printer_id,
        }
    }

    #[test]
    fn kept_choices_return_without_a_warning_only_to_the_same_queue_occurrence() {
        let mut snapshot = choices_snapshot();
        snapshot.printers[0].identity = Some(occurrence(1));
        let mut app = empty_app();
        app.offer_snapshot(snapshot.clone(), false);
        let alpha = snapshot.printers[0].clone();
        select(&mut app, &alpha);
        app.activate(Target::Media);
        let edited = app.options.clone();
        app.activate(Target::Printers);
        select(&mut app, &alpha);
        assert!(!app.failed, "the same occurrence needs no warning");
        app.activate(Target::Printers);
        // Replaced between two reads under the same name: this window never
        // saw it go, but the scheduler reports another occurrence.
        let mut replaced = alpha.clone();
        replaced.identity = Some(occurrence(2));
        let mut later = snapshot.clone();
        later.printers[0] = replaced.clone();
        background_answer(&mut app, Ok(Answer::Snapshot(later.clone())));
        select(&mut app, &replaced);
        assert_eq!(app.options, edited);
        assert!(app.failed);
        assert!(app.message.contains("kept from earlier"));
        // Once looked at here, the choices are this occurrence's, and a copy
        // kept for it returns to it in a later window without a warning.
        let kept = app.kept();
        assert_eq!(kept.queues["Alpha"].identity, Some(occurrence(2)));
        let mut next = empty_app();
        next.offer_snapshot(later, false);
        next.drafts.insert(
            "Alpha".into(),
            QueueDraft::recovered(kept.queues["Alpha"].clone()),
        );
        select(&mut next, &replaced);
        assert_eq!(next.options, edited);
        assert!(!next.failed);
        // A save outcome for the replaced occurrence never clears the choices
        // kept for the queue that took its name.
        next.activate(Target::Printers);
        next.preferences_saved("Alpha", Some(&occurrence(1)), &edited);
        assert!(next.has_draft("Alpha"));
        next.preferences_saved("Alpha", Some(&occurrence(2)), &edited);
        assert!(!next.has_draft("Alpha"));
    }

    /// The pager ends on the last page with something on it, whatever the
    /// window's height: Next never shows an empty list.
    #[test]
    fn the_last_page_of_printers_and_jobs_is_never_empty() {
        let names = (0..37).map(|i| format!("Printer{i}")).collect::<Vec<_>>();
        let names = names.iter().map(String::as_str).collect::<Vec<_>>();
        let jobs = (1..38).map(|id| ("Printer0", id)).collect::<Vec<_>>();
        let mut app = empty_app();
        app.offer_snapshot(identity_snapshot(&names, &jobs), false);
        app.stable_at = Instant::now();
        for height in 560..=760 {
            app.resized(900, height);
            for tab in [Target::Printers, Target::Jobs] {
                app.activate(tab.clone());
                let mut seen = 0;
                loop {
                    let rows = view::compute(&app)
                        .controls
                        .iter()
                        .filter(|c| {
                            matches!(c.target, Some(Target::Select(_) | Target::JobInfo(..)))
                        })
                        .count();
                    assert!(rows > 0, "{tab:?} at {height}: page {}", app.page);
                    seen += rows;
                    if !app.enabled(&Target::Next) {
                        break;
                    }
                    app.activate(Target::Next);
                }
                assert_eq!(seen, 37, "{tab:?} at {height}");
            }
        }
    }

    #[test]
    fn the_open_tab_is_painted_unlike_the_others() {
        let mut app = empty_app();
        let tabs = [Target::Printers, Target::Jobs, Target::AddTab];
        for open in &tabs {
            app.activate(open.clone());
            app.hover = None;
            let frame = keep_rendered(app.width, app.height, 1, |canvas| view::frame(canvas, &app));
            let face = |tab: &Target| {
                let area = row_area(&app, tab);
                frame.pixel(area.x + 10, area.centre_y())
            };
            for tab in &tabs {
                assert_eq!(
                    face(tab) == face(&Target::Refresh),
                    tab != open,
                    "{tab:?} while {open:?} is open"
                );
            }
        }
    }

    #[test]
    fn a_hidden_page_reads_nothing_and_reads_at_once_when_shown_again() {
        let mut app = empty_app();
        app.next_refresh = Instant::now();
        app.shown(false);
        assert_eq!(app.next_deadline(), None, "no timer wakes the window");
        app.poll();
        assert!(!app.busy());

        app.next_refresh = Instant::now() + Duration::from_secs(3600);
        app.shown(true);
        let due = app.next_deadline().expect("the page follows CUPS again");
        assert!(due <= Instant::now());
        app.next_refresh = due + Duration::from_secs(3600);
        let paced = app.next_refresh;
        app.shown(true);
        assert_eq!(
            app.next_deadline(),
            Some(paced),
            "told twice that it is shown, it keeps its pace"
        );
    }

    #[test]
    fn saving_keeps_the_printer_open_with_nothing_left_unsaved() {
        for target in [Target::Save, Target::Default] {
            let mut app = empty_app();
            let snapshot = choices_snapshot();
            app.offer_snapshot(snapshot.clone(), false);
            select(&mut app, &snapshot.printers[0]);
            app.activate(Target::Media);
            assert!(app.has_draft("Alpha"));
            let sent = app.options.clone();
            let send = activate_channel(&mut app, target.clone());
            send.send(Ok(Answer::Changed("Saved.".into()))).unwrap();
            app.poll();
            assert_eq!(app.selected.as_ref().unwrap().name, "Alpha");
            assert_eq!(app.options, sent);
            assert_eq!(app.message, "Saved.");
            assert!(!app.has_draft("Alpha") && app.kept().is_empty());
            let default = (target == Target::Default).then_some("Alpha");
            assert_eq!(app.snapshot.default.as_deref(), default);

            // What is changed after it is unsaved again, and the list still
            // says what the default is.
            app.activate(Target::Sides);
            assert!(app.has_draft("Alpha"));
            app.stable_at = Instant::now();
            click(&mut app, Target::Back);
            assert!(app.selected.is_none());
            assert_eq!(app.snapshot.default.as_deref(), default);
        }
    }

    #[test]
    fn back_leaves_a_printer_for_its_page_of_the_list_and_keeps_its_choices() {
        let mut app = empty_app();
        assert!(
            !has_control(&app, &Target::Back),
            "the list has no way back"
        );
        let names = (0..30).map(|i| format!("Printer{i}")).collect::<Vec<_>>();
        let names = names.iter().map(String::as_str).collect::<Vec<_>>();
        let snapshot = identity_snapshot(&names, &[]);
        app.offer_snapshot(snapshot.clone(), false);
        app.stable_at = Instant::now();
        app.activate(Target::Next);
        let page = app.page;
        assert_eq!(page, 1);
        for (width, height) in [(700, 560), (900, 680)] {
            select(&mut app, &snapshot.printers[20]);
            app.resized(width, height);
            let layout = view::compute(&app);
            let back = row_area(&app, &Target::Back);
            assert!(back.right() <= width && back.bottom() <= height);
            assert!(layout
                .controls
                .iter()
                .all(|c| { c.target == Some(Target::Back) || c.area.intersect(back).is_empty() }));
            keep_rendered(width, height, 1, |canvas| view::frame(canvas, &app));
            app.options.copies = 3;
            click(&mut app, Target::Back);
            assert!(app.selected.is_none());
            assert_eq!((app.tab, app.page), (Tab::Printers, page));
            assert!(app.has_draft("Printer20"));
        }

        select(&mut app, &snapshot.printers[20]);
        app.activate(Target::Remove);
        assert!(!has_control(&app, &Target::Back) && !app.enabled(&Target::Back));
    }

    #[test]
    fn a_chosen_discovered_printer_names_its_queue_until_the_person_does() {
        let mut app = empty_app();
        app.offer_snapshot(identity_snapshot(&["office_jet_9010"], &[]), false);
        let found = [
            ("Office Jet 9010", "ipp://one/print"),
            ("Brüder (Labor) #2", "ipp://two/print"),
            ("", "ipp://three/print"),
        ];
        app.discovered = found
            .iter()
            .map(|(model, address)| Device {
                model: (*model).into(),
                address: (*address).into(),
            })
            .collect();
        app.activate(Target::AddTab);
        let choose = |app: &mut App, at: usize| {
            app.activate(Target::Address(found[at].1.into()));
            assert_eq!(app.address.text(), found[at].1);
            app.name.text().to_owned()
        };
        assert_eq!(
            choose(&mut app, 0),
            "Office_Jet_9010_2",
            "CUPS has that name already, in other letters"
        );
        app.stable_at = Instant::now();
        assert!(app.enabled(&Target::Add), "nothing is left to type");
        assert_eq!(choose(&mut app, 1), "Br_der_Labor_2");
        assert_eq!(choose(&mut app, 2), "", "nothing to make a name of");
        assert_eq!(choose(&mut app, 0), "Office_Jet_9010_2");
        app.name.set("Mine");
        assert_eq!(choose(&mut app, 1), "Mine", "a typed name is the person's");
    }

    #[test]
    fn a_queue_name_made_of_any_model_is_one_cups_takes() {
        for model in ["-Laser.", "...", "打印机", &"Wide ".repeat(60), "a/b#c d"] {
            let Some(name) = queue_name(model, &[]) else {
                assert!(!model.contains(|c: char| c.is_ascii_alphanumeric()));
                continue;
            };
            assert!(seeddesk_printing::valid_name(&name), "{name:?}");
        }
    }
}
