//! Shared printing: one dialog, page setup, page layout and CUPS submission.
//! Apps supply content, never printer commands or PDF generators. Discovery
//! and submission run in finite owned workers; a submission is never retried.
mod accepted;
pub use accepted::register_accepted_job;
mod document;
mod output;
pub use document::{
    layout, pdf, pdf_with_options, write_pdf, Content, Document, Mark, PageSetup, Pages,
};
pub use output::{OutputOptions, PageRange, PageSelection};
#[cfg(any(test, feature = "test-support"))]
#[path = "tests.rs"]
pub mod test_support;

use crate::{
    canvas::Canvas,
    choice,
    controls::{self, ButtonStyle, Look},
    dialog::{self, DialogStyle},
    document::SaveError,
    field_input::{Host, View},
    geom::Rect,
    keys,
    localization::{self as loc, text as tr},
    number_field::{self, NumberField, NumberStyle, Part},
    picture::Picture,
    regional,
    shell::{Key, PointerEvent, PointerEventKind, BTN_LEFT},
    text::Text,
    theme,
    widget::{Hierarchy, WidgetInspectionPayload},
    widget_source,
};
use seeddesk_printing::{Client, DocumentSnapshot, Error, Options, Printer, Snapshot};
use seeddesk_ui::ButtonState;
use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Condvar, Mutex, PoisonError,
    },
    thread::JoinHandle,
    time::Duration,
};

pub use seeddesk_app_services::localization::PRINT_LABEL as LABEL;
pub fn shortcut(key: &Key<'_>) -> bool {
    key.acts()
        && !key.repeat
        && crate::commands::Command::print(())
            .shortcuts
            .iter()
            .any(|s| s.matches(&key.press(), key.keysym()))
}

#[derive(Clone, Debug, Default)]
pub struct Settings {
    pub printers: Vec<Printer>,
    pub selected: usize,
    pub options: Options,
    pub page: PageSetup,
    pub output: OutputOptions,
    printer_problems: BTreeMap<String, String>,
    printer_problem_messages: BTreeMap<String, crate::regional::OwnedMessage>,
}
impl Settings {
    pub fn load(&mut self, snapshot: Snapshot) {
        self.printer_problems.clear();
        self.printer_problem_messages.clear();
        self.printers = snapshot
            .printers
            .into_iter()
            .filter(Printer::valid)
            .collect();
        self.selected = snapshot
            .default
            .and_then(|name| self.printers.iter().position(|p| p.name == name))
            .unwrap_or(0);
        self.choose(self.selected);
    }
    pub fn choose(&mut self, index: usize) {
        if let Some(printer) = self.printers.get(index) {
            self.selected = index;
            self.options = printer.defaults.clone();
            self.options.copies = self
                .options
                .copies
                .clamp(1, printer.max_copies.clamp(1, 99));
            if let Some((w, h)) = seeddesk_printing::media_size(&self.options.media) {
                self.page.width_mm = w;
                self.page.height_mm = h;
            }
        }
    }
    pub fn printer(&self) -> Option<&Printer> {
        self.printers.get(self.selected)
    }
    pub fn problem(&self) -> Option<&str> {
        let printer = self.printer()?;
        if let Some(problem) = self.printer_problems.get(&printer.name) {
            return Some(problem);
        }
        if !printer.accepting {
            return Some(crate::localization::text("This printer is not accepting jobs. Choose another printer or check its queue in Settings."));
        }
        if !printer.formats.iter().any(|f| f == "application/pdf") {
            return Some(crate::localization::text("This printer does not accept the document format used for printing. Choose another printer."));
        }
        if seeddesk_printing::media_size(&self.options.media).is_none() {
            return Some(crate::localization::text(
                "Choose a paper size whose dimensions the printer reports.",
            ));
        }
        if !printer.supports(&self.options) {
            return Some(crate::localization::text(
                "Choose settings supported by this printer.",
            ));
        }
        if self.page.size().is_err() {
            return Some(crate::localization::text(
                "Choose a paper size and margins that leave room for the page.",
            ));
        }
        None
    }
    pub fn ready(&self) -> bool {
        self.printer().is_some() && self.problem().is_none()
    }
}

/// The print service boundary, also usable by deterministic app tests.
pub trait Spooler: Send + Sync {
    fn printers(&self) -> Result<Snapshot, Error>;
    fn printer(&self, name: &str) -> Result<Printer, Error>;
    fn submit(
        &self,
        printer: &Printer,
        options: &Options,
        document: &DocumentSnapshot,
        cancel: &AtomicBool,
    ) -> Result<u32, Error>;
}
impl Spooler for Client {
    fn printers(&self) -> Result<Snapshot, Error> {
        self.snapshot()
    }
    fn printer(&self, name: &str) -> Result<Printer, Error> {
        Client::printer(self, name)
    }
    fn submit(
        &self,
        printer: &Printer,
        options: &Options,
        document: &DocumentSnapshot,
        cancel: &AtomicBool,
    ) -> Result<u32, Error> {
        accepted::after_acceptance(
            Client::submit_snapshot(self, printer, options, document, cancel),
            |id| register_accepted_job(&printer.name, id),
        )
    }
}

struct Discovery {
    snapshot: Snapshot,
    problems: BTreeMap<String, crate::regional::OwnedMessage>,
}
fn discover(service: &dyn Spooler, cancel: &AtomicBool) -> Result<Discovery, Error> {
    if cancel.load(Ordering::Acquire) {
        return Err(Error::Cancelled);
    }
    let mut snapshot = service.printers()?;
    let mut problems = BTreeMap::new();
    for printer in &mut snapshot.printers {
        // A dismissed dialog retires this read in the background. Stop before
        // beginning another queue request once cancellation was requested.
        if cancel.load(Ordering::Acquire) {
            return Err(Error::Cancelled);
        }
        match service.printer(&printer.name) {
            Ok(details) => *printer = details,
            Err(error) => {
                problems.insert(
                    printer.name.clone(),
                    crate::localization::owned("print.load.failed", &[], None)
                        .with_message_argument("error", error_message(&error)),
                );
            }
        }
    }
    if cancel.load(Ordering::Acquire) {
        return Err(Error::Cancelled);
    }
    Ok(Discovery { snapshot, problems })
}
#[derive(Clone)]
struct Service(Arc<dyn Spooler>);
impl Default for Service {
    fn default() -> Self {
        Self(Arc::new(Client::local()))
    }
}

enum Answer {
    Printers(Result<Discovery, Error>),
    Submitted(Result<u32, crate::document::SaveError>, bool),
    Exported(Result<PdfExport, crate::document::SaveError>),
    Preview(Result<(Arc<document::PageIndex>, Picture), crate::document::SaveError>),
}
enum PdfExport {
    Saved(std::path::PathBuf),
    Superseded(std::path::PathBuf),
}
#[derive(Clone, Copy)]
enum Work {
    Discovery,
    Preview,
    Submission,
    Export,
}
struct Worker {
    kind: Work,
    receiver: mpsc::Receiver<Answer>,
    thread: Option<JoinHandle<()>>,
    cancel: Arc<AtomicBool>,
    /// The admitted Print this worker prepares, which it may still withdraw.
    admission: Option<Arc<Admission>>,
    retired: bool,
    answered: bool,
}
impl Drop for Worker {
    fn drop(&mut self) {
        if let Some(admission) = &self.admission {
            admission.advance(Phase::Preparing, Phase::Withdrawn);
        }
        self.cancel.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take().filter(|thread| thread.is_finished()) {
            let _ = thread.join();
        }
    }
}

type PrintWork = Box<dyn FnOnce(mpsc::Sender<Answer>, Arc<AtomicBool>) + Send>;

/// Preparation (layout, render, PDF cache) is local and withdrawable by Cancel; Dispatched hands
/// off to the printing service and cannot be recalled, so the dialog must wait for its answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Preparing,
    Withdrawn,
    Dispatched,
}
/// One admitted Print's phase, shared by the dialog and its worker. Exactly
/// one of withdrawal and dispatch wins the move away from preparation.
struct Admission {
    phase: Mutex<Phase>,
    changed: Condvar,
}
impl Admission {
    fn new() -> Self {
        Self {
            phase: Mutex::new(Phase::Preparing),
            changed: Condvar::new(),
        }
    }
    fn phase(&self) -> Phase {
        *self.phase.lock().unwrap_or_else(PoisonError::into_inner)
    }
    fn advance(&self, from: Phase, to: Phase) -> bool {
        let mut phase = self.phase.lock().unwrap_or_else(PoisonError::into_inner);
        if *phase != from {
            return false;
        }
        *phase = to;
        self.changed.notify_all();
        true
    }
    #[cfg(any(test, feature = "test-support"))]
    fn settled(&self) -> Phase {
        let phase = self.phase.lock().unwrap_or_else(PoisonError::into_inner);
        *self
            .changed
            .wait_while(phase, |phase| *phase == Phase::Preparing)
            .unwrap_or_else(PoisonError::into_inner)
    }
}
/// Withdraws an admitted Print its worker leaves without dispatching it,
/// whether by a preparation error or an unwinding panic, so nothing waits on
/// a phase that would otherwise never move. A won dispatch stays dispatched.
struct Settle(Arc<Admission>);
impl Drop for Settle {
    fn drop(&mut self) {
        self.0.advance(Phase::Preparing, Phase::Withdrawn);
    }
}
/// What a test holds an admitted Print at, to choose an interleaving.
#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Preparing,
    Prepared,
}
#[cfg(any(test, feature = "test-support"))]
type Hold = Arc<dyn Fn(Stage) + Send + Sync>;

#[must_use]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dismissal {
    /// The dialog closed; it was not preparing a Print.
    Closed,
    /// The dialog closed and withdrew a Print before anything reached the
    /// printing service. Its receipt reports the cancellation.
    Withdrawn,
    /// The printing service already has the document; the dialog stays
    /// until the service confirms the result.
    Waiting,
}

/// The identity of one admitted Print, independent of discovery and preview work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SubmissionTicket(u64);

#[derive(Clone, Debug)]
pub enum SubmissionOutcome {
    Accepted {
        destination: String,
        id: u32,
    },
    SavedPdf {
        path: std::path::PathBuf,
    },
    /// A later save action withdrew this export's permission to replace the file.
    SupersededPdf {
        path: std::path::PathBuf,
    },
    Failed {
        error: crate::document::SaveError,
        uncertain: bool,
    },
}
#[derive(Clone, Debug)]
pub struct SubmissionReceipt {
    pub ticket: SubmissionTicket,
    pub outcome: SubmissionOutcome,
}

/// Frozen options/content for one save chooser. A late chooser answer cannot
/// save a replacement print dialog's document or supersede a newer Print.
pub struct PdfSaveRequest {
    id: u64,
    document: Arc<Document>,
    setup: PageSetup,
    options: OutputOptions,
}

/// Discriminant is the command offset from PRINT_DIALOG_START; keep existing values stable and
/// reorder via SETTINGS/BUTTONS.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
enum Control {
    Printer = 0,
    Copies = 1,
    Paper = 2,
    Orientation = 3,
    Margins = 4,
    Sides = 5,
    Colour = 6,
    PreviewPage = 7,
    Cancel = 8,
    Refresh = 9,
    Print = 10,
    SavePdf = 11,
    Pages = 12,
    Reverse = 13,
    PerSheet = 14,
    Scale = 15,
    Collate = 16,
}
impl Control {
    const ALL: [Self; TARGETS] = [
        Self::Printer,
        Self::Copies,
        Self::Paper,
        Self::Orientation,
        Self::Margins,
        Self::Sides,
        Self::Colour,
        Self::PreviewPage,
        Self::Cancel,
        Self::Refresh,
        Self::Print,
        Self::SavePdf,
        Self::Pages,
        Self::Reverse,
        Self::PerSheet,
        Self::Scale,
        Self::Collate,
    ];
    const fn from_id(id: usize) -> Option<Self> {
        if id < TARGETS {
            Some(Self::ALL[id])
        } else {
            None
        }
    }
    const fn id(self) -> usize {
        self as usize
    }
    const fn is_output(self) -> bool {
        matches!(
            self,
            Self::Pages | Self::Reverse | Self::PerSheet | Self::Scale | Self::Collate
        )
    }
    const fn command_icon(self) -> crate::icon::Common {
        use crate::icon::{CommandIcon, Common};
        match self {
            Self::Cancel => Common::Close,
            Self::Refresh => Common::Redo,
            Self::Print => Common::Command(CommandIcon::Print),
            Self::SavePdf => Common::Save,
            _ => Common::Command(CommandIcon::Settings),
        }
    }
}

#[derive(Clone, Copy)]
struct NumberSpec {
    control: Control,
    caption: &'static str,
    control_id: &'static str,
}
const NUMBER_SPECS: [NumberSpec; 3] = [
    NumberSpec {
        control: Control::Copies,
        caption: "Copies",
        control_id: "print.copies",
    },
    NumberSpec {
        control: Control::Margins,
        caption: "Margins",
        control_id: "print.margins",
    },
    NumberSpec {
        control: Control::Scale,
        caption: "Scale",
        control_id: "print.scale",
    },
];

const CANCEL: usize = Control::Cancel.id();
const PRINT: usize = Control::Print.id();
const SAVE_PDF: usize = Control::SavePdf.id();
const PAGES: usize = Control::Pages.id();
const TARGETS: usize = 17;
const SETTINGS: [usize; 13] = [
    Control::Printer.id(),
    Control::Copies.id(),
    Control::Collate.id(),
    Control::Paper.id(),
    Control::Orientation.id(),
    Control::Margins.id(),
    Control::Sides.id(),
    Control::Colour.id(),
    PAGES,
    Control::PerSheet.id(),
    Control::Scale.id(),
    Control::Reverse.id(),
    Control::PreviewPage.id(),
];
/// The dialog's buttons, left to right: Print stays last.
const BUTTONS: [usize; 4] = [CANCEL, Control::Refresh.id(), SAVE_PDF, PRINT];
const PER_SHEET_CHOICES: [u8; 6] = [1, 2, 4, 6, 9, 16];
/// Collation as a press steps through it: the queue's own default first.
const COLLATE_CHOICES: [Option<bool>; 3] = [None, Some(true), Some(false)];

fn fmt_arg(key: &'static str, arg: &str, value: &str) -> String {
    loc::format(key, &[(arg, value)])
}
fn localized_error(key: &'static str) -> SaveError {
    SaveError::Owned(loc::owned(key, &[], None))
}
fn cycle_index(at: usize, count: usize, step: isize) -> usize {
    (at as isize + step).rem_euclid(count.max(1) as isize) as usize
}
fn cycle_choice<T: PartialEq + Clone>(values: &[T], current: &T, step: isize) -> Option<T> {
    if values.is_empty() {
        return None;
    }
    let at = values.iter().position(|v| v == current).unwrap_or(0);
    Some(values[cycle_index(at, values.len(), step)].clone())
}
fn sync_unedited(field: &mut NumberField, target: f64) {
    if field.text() == field.format().write(field.value()) && field.value() != target {
        field.set_value(target);
    }
}
fn region_is_rect(region: &seeddesk_app_ui::inventory::Region, area: Rect) -> bool {
    region.is_rect(area.x, area.y, area.width, area.height)
}
fn to_inventory_value<T: serde::Serialize>(
    value: Option<T>,
) -> Option<seeddesk_app_ui::inventory::Value> {
    value
        .and_then(|v| serde_json::to_value(v).ok())
        .and_then(|v| serde_json::from_value(v).ok())
}

/// PDF readiness is independent of the printer service. An unavailable reason
/// belongs beside the PDF action, with an explicit `Flow::retry_pdf` action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PdfStatus {
    Preparing,
    Ready,
    Unavailable(String),
}

struct Numbers {
    copies: NumberField,
    margin: NumberField,
    scale: NumberField,
    /// The pages field as typed, which applies only once it reads as pages.
    pages: crate::field::Field,
}
impl Default for Numbers {
    fn default() -> Self {
        Self {
            copies: NumberField::whole(1, 1, 99),
            scale: NumberField::new(
                100.0,
                crate::slider::Range::new(10.0, 400.0).stepped(1.0),
                crate::slider::Steps {
                    fine: 5.0,
                    coarse: 25.0,
                },
                number_field::Format::whole().with_unit("%"),
            ),
            pages: crate::field::Field::new(""),
            margin: NumberField::new(
                15.0,
                crate::slider::Range::new(5.0, 50.0).stepped(1.0),
                crate::slider::Steps {
                    fine: 1.0,
                    coarse: 5.0,
                },
                number_field::Format::whole().with_unit("mm"),
            ),
        }
    }
}
#[derive(Default)]
pub struct Flow {
    service: Service,
    pub settings: Settings,
    document: Option<Arc<Document>>,
    page_index: Option<(PageSetup, Arc<document::PageIndex>)>,
    cache_directory: Option<std::path::PathBuf>,
    pending: Option<(Work, PrintWork)>,
    text: Option<Text>,
    worker: Option<Worker>,
    submitting: bool,
    /// The admitted Print while it may still be withdrawn; gone once it was
    /// dispatched, withdrawn or settled.
    preparation: Option<Arc<Admission>>,
    #[cfg(any(test, feature = "test-support"))]
    hold: Option<Hold>,
    submission_serial: u64,
    submission_ticket: Option<SubmissionTicket>,
    submission_destination: Option<String>,
    submission_receipt: Option<SubmissionReceipt>,
    pdf_request_serial: u64,
    pending_pdf_request: Option<u64>,
    pdf_chooser: Option<(PdfSaveRequest, crate::file_question::Asked)>,
    pdf_service: Option<crate::document::save_order::Service>,
    pdf_status_seen: Option<PdfStatus>,
    completed: bool,
    uncertain: bool,
    message: String,
    owned_message: Option<crate::localization::OwnedMessage>,
    complaint: Option<String>,
    complaint_message: Option<crate::document::SaveError>,
    /// Why the pages typed cannot be printed yet; the last pages that could
    /// stay chosen meanwhile.
    pages_problem: Option<String>,
    focus: usize,
    numbers: Numbers,
    number_hover: Option<(usize, Part)>,
    number_press: Option<(usize, Part)>,
    orientation_hover: Option<usize>,
    orientation_press: Option<usize>,
    /// Whether the person said which way the paper lies, which then holds for later documents too.
    orientation_chosen: bool,
    /// Whether a press began in the pages field, whose caret and selection
    /// the shared field input then owns until it is let go.
    pages_press: bool,
    hovered: Option<usize>,
    pressed: Option<usize>,
    placed: dialog::Placed,
    rows: Vec<(Rect, String, bool)>,
    preview: Option<Picture>,
    preview_page: usize,
    page_count: usize,
    preview_dirty: bool,
    settings_area: Rect,
    settings_offset: i64,
    scrollbar: crate::scrollbar::Scrollbar,
    scroll_hold: Option<crate::scrollbar::Hold>,
}
impl Flow {
    fn set_message(&mut self, key: &'static str, arguments: &[(&str, &str)]) {
        self.owned_message = Some(crate::localization::owned(key, arguments, None));
        self.refresh_language();
    }
    /// Update only the displayed words; the exact print snapshot/options remain fixed.
    pub fn refresh_language(&mut self) -> bool {
        let mut changed = false;
        if let Some(owned) = &self.owned_message {
            if let Ok(shown) = crate::regional::render_message(owned) {
                if shown != self.message {
                    self.message = shown;
                    changed = true;
                }
            }
        }
        if let Some(message) = &self.complaint_message {
            if let Ok(shown) = message.render() {
                if self.complaint.as_ref() != Some(&shown) {
                    self.complaint = Some(shown);
                    changed = true;
                }
            }
        }
        for (name, message) in &self.settings.printer_problem_messages {
            if let Ok(shown) = crate::regional::render_message(message) {
                if self.settings.printer_problems.get(name) != Some(&shown) {
                    self.settings.printer_problems.insert(name.clone(), shown);
                    changed = true;
                }
            }
        }
        changed
    }
    fn set_complaint(&mut self, message: crate::document::SaveError) {
        self.complaint = message.render().ok();
        self.complaint_message = Some(message);
    }
    fn clear_complaint(&mut self) {
        self.complaint = None;
        self.complaint_message = None;
    }

    pub fn with_spooler(service: Arc<dyn Spooler>) -> Self {
        Self {
            service: Service(service),
            ..Self::for_app("seeddesk-printing-tests")
        }
    }

    pub fn for_app(directory_name: &str) -> Self {
        Self {
            cache_directory: crate::homes::Home::Cache
                .app_directory(directory_name)
                .map(|p| p.join("printing")),
            ..Self::default()
        }
    }

    /// Use a shared save service already prepared by application startup, or a
    /// deterministic fixture. Otherwise the first explicit print/PDF action
    /// requests the process's service without waiting for its initialization.
    pub fn with_pdf_service(mut self, service: crate::document::save_order::Service) -> Self {
        self.pdf_service = Some(service);
        self
    }

    fn request_pdf_service(&mut self) {
        self.pdf_service
            .get_or_insert_with(crate::document::save_order::Service::session);
        self.pdf_status_seen = Some(self.pdf_status());
    }

    pub fn pdf_status(&self) -> PdfStatus {
        use crate::document::save_order::Status;
        match self.pdf_service.as_ref().map(|service| service.status()) {
            None | Some(Status::Preparing) => PdfStatus::Preparing,
            Some(Status::Ready(_)) => PdfStatus::Ready,
            Some(Status::Unavailable(reason)) => PdfStatus::Unavailable(reason),
        }
    }

    /// Retry only PDF startup that failed. A previous Save request is never
    /// replayed: the person chooses Save as PDF again once startup is ready.
    pub fn retry_pdf(&mut self) -> bool {
        if !self.active() {
            return false;
        }
        self.request_pdf_service();
        self.pdf_service.as_ref().unwrap().retry()
    }

    fn poll_pdf_service(&mut self) -> bool {
        if !self.active() || self.pdf_service.is_none() {
            return false;
        }
        let status = self.pdf_status();
        let changed = self.pdf_status_seen.as_ref() != Some(&status);
        self.pdf_status_seen = Some(status);
        changed
    }

    pub fn active(&self) -> bool {
        self.document.is_some()
    }
    pub fn busy(&self) -> bool {
        self.pending.is_some() || self.worker.as_ref().is_some_and(|worker| !worker.retired)
    }
    /// Latest admitted Print; opening or dismissing a dialog preserves it.
    pub fn submission_ticket(&self) -> Option<SubmissionTicket> {
        self.submission_ticket
    }
    pub fn submission_pending(&self) -> Option<SubmissionTicket> {
        self.submission_ticket.filter(|_| self.submitting)
    }
    fn withdrawable(&self) -> bool {
        self.submitting
            && self
                .preparation
                .as_ref()
                .is_some_and(|admission| admission.phase() != Phase::Dispatched)
    }
    /// The final result stays owned here until the next admitted Print.
    pub fn submission_receipt(&self) -> Option<&SubmissionReceipt> {
        self.submission_receipt.as_ref()
    }

    /// Save the open print snapshot to an explicitly chosen PDF destination.
    /// This needs no discovered printer. The caller owns chooser confirmation.
    pub fn save_pdf(&mut self, destination: std::path::PathBuf) {
        if let Some(request) = self.prepare_pdf() {
            self.save_pdf_request(request, destination);
        }
    }

    /// PDF output does not depend on printer discovery or a completed preview.
    pub fn can_save_pdf(&self) -> bool {
        self.active()
            && self.pdf_chooser.is_none()
            && !self.submitting
            && !self.completed
            && !self.uncertain
            && self.pdf_status() == PdfStatus::Ready
    }

    /// Ask where to save the current print snapshot, using the shared native
    /// file question and its overwrite confirmation. Returns whether it asked.
    /// Drive `poll` and `wait` as usual; no caller-owned chooser is needed.
    pub fn choose_pdf(&mut self) -> bool {
        let Some(request) = self.prepare_pdf() else {
            return false;
        };
        let filter =
            crate::files::Filter::named(crate::localization::text("PDF documents"), ["pdf"]);
        let title: String = request
            .document
            .title
            .chars()
            .map(|character| {
                if character.is_control() || matches!(character, '/' | '\\') {
                    '_'
                } else {
                    character
                }
            })
            .collect();
        let name = filter.ended_the_right_way(title.trim());
        let name = if title.trim().is_empty()
            || matches!(title.trim(), "." | "..")
            || crate::files::invalid_name_reason(&name).is_some()
        {
            "Document.pdf".to_owned()
        } else {
            name
        };
        let asked = crate::file_question::Question::new(crate::file_question::Purpose::Save)
            .called(
                crate::localization::text("Save as PDF"),
                crate::localization::text("Save"),
            )
            .suggesting(name)
            .offering(vec![filter])
            .ask();
        self.pdf_chooser = Some((request, asked));
        true
    }

    pub fn choosing_pdf(&self) -> bool {
        self.pdf_chooser.is_some()
    }

    fn poll_pdf_chooser(&mut self) -> bool {
        let Some(answer) = self
            .pdf_chooser
            .as_mut()
            .and_then(|(_, asked)| asked.poll())
        else {
            return false;
        };
        let (request, _) = self.pdf_chooser.take().unwrap();
        if self.pending_pdf_request != Some(request.id) || !self.can_save_pdf() {
            return true;
        }
        match answer {
            crate::file_question::Answer::Files { files, replace, .. } => {
                if let Some(destination) = files.into_iter().next() {
                    // A name chosen because nothing stood there is only
                    // created; the person agreed to replace nothing.
                    let publication = if replace.contains(&destination) {
                        crate::document::save_order::Publication::Replace
                    } else {
                        crate::document::save_order::Publication::New
                    };
                    self.save_pdf_request_as(request, destination, publication);
                } else {
                    self.pending_pdf_request = None;
                }
            }
            crate::file_question::Answer::Cancelled => self.pending_pdf_request = None,
            crate::file_question::Answer::Unavailable(reason) => {
                self.pending_pdf_request = None;
                self.set_complaint(crate::document::SaveError::External(reason));
            }
            crate::file_question::Answer::Item { .. } => {
                self.pending_pdf_request = None;
                self.set_complaint(crate::document::SaveError::Owned(
                    crate::localization::owned(
                        "Choose a file on disk to save this PDF.",
                        &[],
                        None,
                    ),
                ));
            }
        }
        true
    }

    /// Capture the explicit PDF action before opening the ordinary save chooser.
    pub fn prepare_pdf(&mut self) -> Option<PdfSaveRequest> {
        if !self.active() {
            return None;
        }
        self.request_pdf_service();
        if !self.can_save_pdf() {
            return None;
        }
        let document = self.document.clone()?;
        self.pdf_request_serial = self
            .pdf_request_serial
            .checked_add(1)
            .expect("PDF chooser identity exhausted");
        self.pending_pdf_request = Some(self.pdf_request_serial);
        Some(PdfSaveRequest {
            id: self.pdf_request_serial,
            document,
            setup: self.settings.page,
            options: self.settings.output.clone(),
        })
    }

    /// Consume only the latest chooser answer for this still-open print flow.
    /// It replaces whatever stands at `destination`, as an answer the person
    /// agreed to replace does.
    pub fn save_pdf_request(&mut self, request: PdfSaveRequest, destination: std::path::PathBuf) {
        self.save_pdf_request_as(
            request,
            destination,
            crate::document::save_order::Publication::Replace,
        );
    }

    pub fn save_pdf_request_as(
        &mut self,
        request: PdfSaveRequest,
        destination: std::path::PathBuf,
        publication: crate::document::save_order::Publication,
    ) {
        if self.pending_pdf_request != Some(request.id) || !self.can_save_pdf() {
            return;
        }
        let crate::document::save_order::Status::Ready(owner) =
            self.pdf_service.as_ref().unwrap().status()
        else {
            return;
        };
        // This is the actual Save action, after the destination was chosen.
        // Keep its order before dispatching any worker or filesystem work.
        let intent = crate::document::save_order::Intent::capture();
        self.admit_submission(None);
        self.start(Work::Export, move |sender, cancel| {
            let result = document::write_pdf_ordered(
                &request.document,
                request.setup,
                &request.options,
                &cancel,
                &destination,
                &owner,
                intent,
                publication,
            )
            .map(|published| {
                if published {
                    PdfExport::Saved(destination)
                } else {
                    PdfExport::Superseded(destination)
                }
            });
            let _ = sender.send(Answer::Exported(result));
        });
        self.set_message("Saving the selected pages as PDF…", &[]);
    }

    fn admit_submission(&mut self, destination: Option<String>) {
        self.pending_pdf_request = None;
        self.pdf_chooser = None;
        self.submission_serial = self
            .submission_serial
            .checked_add(1)
            .expect("print admission identity exhausted");
        self.submission_ticket = Some(SubmissionTicket(self.submission_serial));
        self.submission_destination = destination;
        self.submission_receipt = None;
        self.submitting = true;
    }

    fn record_receipt(&mut self, outcome: SubmissionOutcome) {
        if let Some(ticket) = self.submission_ticket {
            self.submission_receipt = Some(SubmissionReceipt { ticket, outcome });
        }
    }

    fn settle_submission(
        &mut self,
        result: &Result<u32, crate::document::SaveError>,
        uncertain: bool,
    ) {
        let outcome = match result {
            Ok(id) => SubmissionOutcome::Accepted {
                destination: self.submission_destination.clone().unwrap_or_default(),
                id: *id,
            },
            Err(error) => SubmissionOutcome::Failed {
                error: error.clone(),
                uncertain,
            },
        };
        self.record_receipt(outcome);
        self.submitting = false;
        self.preparation = None;
    }
    /// Block until the admitted Print is Dispatched (true) or Withdrawn (false), advancing past
    /// queued retired work so tests remain scheduling-independent.
    #[cfg(any(test, feature = "test-support"))]
    pub fn finish_preparation_for_test(&mut self) -> bool {
        let Some(admission) = self.preparation.clone() else {
            return false;
        };
        while matches!(self.pending, Some((Work::Submission, _))) {
            if let Some(thread) = self.worker.as_mut().and_then(|w| w.thread.take()) {
                thread.join().expect("the injected print worker completes");
            }
            self.poll();
        }
        admission.settled() == Phase::Dispatched
    }
    /// Finish finite work in an app test using an injected spooler. Joining
    /// before polling makes the result independent of thread scheduling.
    #[cfg(feature = "test-support")]
    pub fn finish_work_for_test(&mut self) {
        while self.worker.is_some()
            || self.pending.is_some()
            || (self.active() && self.preview_dirty)
        {
            if let Some(thread) = self.worker.as_mut().and_then(|w| w.thread.take()) {
                thread.join().expect("the injected print worker completes");
            }
            self.poll();
        }
    }
    /// Freeze the app's current content, including unsaved edits.
    pub fn open(&mut self, document: Document) {
        if self.active() {
            return;
        }
        self.request_pdf_service();
        if !self.orientation_chosen {
            self.settings.page.landscape = document.lies_across();
        }
        self.document = Some(Arc::new(document));
        self.pending_pdf_request = None;
        self.pdf_chooser = None;
        self.page_index = None;
        self.preview = None;
        self.page_count = 0;
        self.text = Text::new().ok();
        self.completed = false;
        self.uncertain = false;
        self.clear_complaint();
        self.preview_page = 0;
        self.preview_dirty = true;
        self.focus = 0;
        self.sync_numbers();
        self.settings_offset = 0;
        self.scroll_hold = None;
        self.set_message("Finding printers…", &[]);
        self.refresh();
    }
    fn start(
        &mut self,
        kind: Work,
        work: impl FnOnce(mpsc::Sender<Answer>, Arc<AtomicBool>) + Send + 'static,
    ) {
        let work: PrintWork = Box::new(work);
        if let Some(worker) = &mut self.worker {
            worker.cancel.store(true, Ordering::Release);
            worker.retired = true;
            self.pending = Some((kind, work));
            return;
        }
        self.start_ready(kind, work);
    }
    fn start_ready(&mut self, kind: Work, work: PrintWork) {
        let (sender, receiver) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        match std::thread::Builder::new()
            .name("printing".into())
            .spawn(move || work(sender, worker_cancel))
        {
            Ok(thread) => {
                self.worker = Some(Worker {
                    kind,
                    receiver,
                    thread: Some(thread),
                    cancel,
                    admission: matches!(kind, Work::Submission)
                        .then(|| self.preparation.clone())
                        .flatten(),
                    retired: false,
                    answered: false,
                })
            }
            Err(_) => {
                if let Some(admission) = self.preparation.take() {
                    admission.advance(Phase::Preparing, Phase::Withdrawn);
                }
                let error =
                    localized_error("Printing could not start. Close this dialog and try again.");
                if matches!(kind, Work::Submission | Work::Export) {
                    self.settle_submission(&Err(error.clone()), false);
                }
                self.set_complaint(error);
            }
        }
    }
    fn update_preview(&mut self) {
        if !self.preview_dirty || self.busy() || !self.active() {
            return;
        }
        self.preview_dirty = false;
        let document = self.document.as_ref().unwrap().clone();
        let setup = self.settings.page;
        let index = self.preview_page;
        let cached = self
            .page_index
            .as_ref()
            .filter(|(_, index)| index.setup == setup)
            .map(|(_, index)| index.clone());
        self.start(Work::Preview, move |sender, cancel| {
            let abort = || cancel.load(Ordering::Acquire);
            let result = cached
                .map(Ok)
                .unwrap_or_else(|| {
                    document::PageIndex::build(&document, setup, &abort).map(Arc::new)
                })
                .and_then(|pages| {
                    pages
                        .render(&document, index.min(pages.len() - 1), &abort)
                        .map(|picture| (pages, picture))
                });
            if !abort() {
                let _ = sender.send(Answer::Preview(result));
            }
        });
    }
    fn refresh(&mut self) {
        if self.submitting {
            return;
        }
        let service = self.service.clone();
        self.start(Work::Discovery, move |sender, cancel| {
            let _ = sender.send(Answer::Printers(discover(service.0.as_ref(), &cancel)));
        });
    }
    pub fn dismiss(&mut self) {
        let _ = self.try_dismiss();
    }
    /// Withdraws a Print still in preparation (recording cancellation in its receipt), but keeps
    /// the dialog open if already sent to the service until the result arrives.
    pub fn try_dismiss(&mut self) -> Dismissal {
        let mut dismissal = Dismissal::Closed;
        if self.submitting {
            // A worker that already left without dispatching withdrew itself.
            let withdrawn = self.preparation.take().is_some_and(|admission| {
                admission.advance(Phase::Preparing, Phase::Withdrawn)
                    || admission.phase() == Phase::Withdrawn
            });
            if !withdrawn {
                self.set_message(
                    "Waiting for the printing service to confirm the result…",
                    &[],
                );
                return Dismissal::Waiting;
            }
            self.settle_submission(
                &Err(crate::document::SaveError::Owned(error_message(
                    &Error::Cancelled,
                ))),
                false,
            );
            dismissal = Dismissal::Withdrawn;
        }
        if let Some(worker) = &mut self.worker {
            worker.cancel.store(true, Ordering::Release);
            worker.retired = true;
        }
        self.pending = None;
        self.pending_pdf_request = None;
        self.pdf_chooser = None;
        self.document = None;
        self.text = None;
        self.page_index = None;
        self.preview = None;
        self.preview_dirty = false;
        self.rows.clear();
        dismissal
    }
    pub fn wait(&self) -> Option<Duration> {
        if self.worker.is_some() || self.pending.is_some() || (self.active() && self.preview_dirty)
        {
            Some(Duration::from_millis(50))
        } else {
            (self.choosing_pdf() || (self.active() && self.pdf_status() == PdfStatus::Preparing))
                .then_some(crate::file_question::Asked::POLL)
        }
    }
    pub fn poll(&mut self) -> bool {
        let startup_changed = self.poll_pdf_service();
        let dispatched = self.poll_dispatch();
        let worker_changed = self.poll_worker();
        let chooser_changed = self.poll_pdf_chooser();
        startup_changed || dispatched || worker_changed || chooser_changed
    }
    /// Once the printing service has the document, Cancel can no longer
    /// withdraw it; redraw so the dialog shows that.
    fn poll_dispatch(&mut self) -> bool {
        if self
            .preparation
            .as_ref()
            .is_some_and(|admission| admission.phase() == Phase::Dispatched)
        {
            self.preparation = None;
            return true;
        }
        false
    }
    fn poll_worker(&mut self) -> bool {
        let language_changed = self.refresh_language();
        self.update_preview();
        let answer = self.worker.as_ref().filter(|w| !w.answered).and_then(|w| match w.receiver.try_recv() {
            Ok(answer) => Some(answer), Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(match w.kind {
                Work::Discovery => Answer::Printers(Err(Error::Unavailable)),
                Work::Preview => Answer::Preview(Err(localized_error("The print preview could not be prepared. Close this dialog and try again."))),
                Work::Export => Answer::Exported(Err(crate::document::SaveError::External("The PDF worker stopped before confirming the saved file. Check the destination before trying again.".into()))),
                Work::Submission => {
                    // Only a withdrawn admission proves that the service was
                    // never called; a lost reply alone says nothing about it.
                    let withdrawn = w.admission.as_ref().is_some_and(|admission| admission.phase() == Phase::Withdrawn);
                    let message = if withdrawn {
                        "Printing could not start. Close this dialog and try again."
                    } else {
                        "The print worker stopped before confirming the result. Check the printer queue before trying again."
                    };
                    Answer::Submitted(Err(localized_error(message)), !withdrawn)
                },
            }),
        });
        let visible = self.worker.as_ref().is_some_and(|worker| !worker.retired) && self.active();
        if answer.is_some() {
            if let Some(worker) = &mut self.worker {
                worker.answered = true;
            }
        }
        if self.worker.as_ref().is_some_and(|worker| {
            worker
                .thread
                .as_ref()
                .map_or(worker.answered, |thread| thread.is_finished())
        }) {
            self.worker = None;
            if let Some((kind, work)) = self.pending.take() {
                self.start_ready(kind, work);
            }
        }
        let Some(answer) = answer.filter(|_| visible) else {
            return language_changed;
        };
        match answer {
            Answer::Printers(result) => match result {
                Ok(discovery) => {
                    self.settings.load(discovery.snapshot);
                    self.settings.printer_problem_messages = discovery.problems;
                    self.settings.printer_problems = self
                        .settings
                        .printer_problem_messages
                        .iter()
                        .filter_map(|(name, message)| {
                            crate::regional::render_message(message)
                                .ok()
                                .map(|shown| (name.clone(), shown))
                        })
                        .collect();
                    self.sync_numbers();
                    self.preview_dirty = true;
                    self.set_message(if self.settings.printers.is_empty() {
                        "No printers are configured. Add a printer on the Printers page in Settings, then Refresh."
                    } else {
                        "Choose a printer and page setup. Tab moves between settings; arrows change them."
                    }, &[]);
                    self.clear_complaint();
                }
                Err(error) => {
                    self.set_complaint(crate::document::SaveError::Owned(error_message(&error)))
                }
            },
            Answer::Preview(result) => match result {
                Ok((index, picture)) => {
                    self.page_count = index.len();
                    self.preview_page = self.preview_page.min(index.len() - 1);
                    self.page_index = Some((index.setup, index));
                    self.preview = Some(picture);
                }
                Err(error) => {
                    self.preview = None;
                    self.set_complaint(error);
                }
            },
            Answer::Submitted(result, uncertain) => {
                self.settle_submission(&result, uncertain);
                self.uncertain = uncertain;
                match result {
                    Ok(id) => {
                        self.completed = true;
                        self.set_message(
                            "print.submitted",
                            &[("id", &crate::regional::integer(id))],
                        );
                        self.clear_complaint();
                    }
                    Err(error) => self.set_complaint(error),
                }
            }
            Answer::Exported(result) => {
                self.submitting = false;
                let outcome = match &result {
                    Ok(PdfExport::Saved(path)) => {
                        SubmissionOutcome::SavedPdf { path: path.clone() }
                    }
                    Ok(PdfExport::Superseded(path)) => {
                        SubmissionOutcome::SupersededPdf { path: path.clone() }
                    }
                    Err(error) => SubmissionOutcome::Failed {
                        error: error.clone(),
                        uncertain: false,
                    },
                };
                self.record_receipt(outcome);
                match result {
                    Ok(PdfExport::Saved(path)) => {
                        self.completed = true;
                        self.clear_complaint();
                        self.set_message(
                            "PDF saved to {path}.",
                            &[("path", &path.to_string_lossy())],
                        );
                    }
                    Ok(PdfExport::Superseded(_)) => {
                        self.completed = true;
                        self.clear_complaint();
                        self.set_message("A newer save was requested for this PDF. This export did not replace the file.", &[]);
                    }
                    Err(error) => self.set_complaint(error),
                }
            }
        }
        true
    }
    fn submit(&mut self) {
        self.commit_numbers();
        if self.busy()
            || self.completed
            || self.uncertain
            || !self.settings.ready()
            || self.complaint.is_some()
        {
            return;
        }
        let Some(printer) = self.settings.printer().cloned() else {
            return;
        };
        let Some(document) = self.document.clone() else {
            return;
        };
        let options = self.settings.options.clone();
        let page = self.settings.page;
        let output = self.settings.output.clone();
        let service = self.service.clone();
        let Some(cache) = self.cache_directory.clone() else {
            self.set_complaint(localized_error(
                "The print document has no cache directory in this session.",
            ));
            return;
        };
        self.admit_submission(Some(printer.name.clone()));
        let admission = Arc::new(Admission::new());
        self.preparation = Some(admission.clone());
        #[cfg(any(test, feature = "test-support"))]
        let hold = self.hold.clone();
        self.start(Work::Submission, move |sender, worker_cancel| {
            let admission = Settle(admission);
            #[cfg(any(test, feature = "test-support"))]
            if let Some(hold) = &hold {
                hold(Stage::Preparing);
            }
            let prepared = document::pdf_snapshot(&document, page, &output, &worker_cancel, &cache)
                .map(|bytes| {
                    bytes
                        .with_title(&document.title)
                        .with_collation(output.collate)
                });
            #[cfg(any(test, feature = "test-support"))]
            if let Some(hold) = &hold {
                hold(Stage::Prepared);
            }
            let (result, uncertain) = match prepared {
                // Irreversible dispatch boundary: keep nothing slow between this transition and
                // service.submit().
                Ok(snapshot) if admission.0.advance(Phase::Preparing, Phase::Dispatched) => {
                    match service
                        .0
                        .submit(&printer, &options, &snapshot, &worker_cancel)
                    {
                        Ok(id) => (Ok(id), false),
                        Err(error) => {
                            let uncertain = error == Error::Uncertain;
                            (
                                Err(crate::document::SaveError::Owned(error_message(&error))),
                                uncertain,
                            )
                        }
                    }
                }
                Ok(_) => (
                    Err(crate::document::SaveError::Owned(error_message(
                        &Error::Cancelled,
                    ))),
                    false,
                ),
                Err(error) => (Err(error), false),
            };
            let _ = sender.send(Answer::Submitted(result, uncertain));
        });
        self.set_message("Laying out pages and sending them to the printer…", &[]);
    }
    fn setting_label(&self, control: Control) -> (String, bool) {
        let enabled = !self.busy() && !self.completed && !self.uncertain;
        // What happens to the pages depends on no printer, so it can be set
        // while printers are still being found.
        let output = !self.submitting && !self.completed && !self.uncertain;
        let printer = self.settings.printer();
        let has_printer = printer.is_some();
        match control {
            Control::Printer => {
                let name = printer.map(|p| p.name.as_str()).unwrap_or(tr("No printer"));
                let label =
                    loc::format_with_detail("print.printer", &[("name", name)], "Printer", name);
                (label, enabled && !self.settings.printers.is_empty())
            }
            Control::Copies => (
                fmt_arg(
                    "print.copies",
                    "count",
                    &regional::integer(self.settings.options.copies.max(1)),
                ),
                enabled && has_printer,
            ),
            Control::Paper => (
                fmt_arg(
                    "print.paper",
                    "paper",
                    &paper_label(&self.settings.options.media),
                ),
                enabled && has_printer,
            ),
            Control::Orientation => (
                fmt_arg(
                    "print.orientation",
                    "orientation",
                    tr(if self.settings.page.landscape {
                        "Landscape"
                    } else {
                        "Portrait"
                    }),
                ),
                enabled,
            ),
            Control::Margins => (
                fmt_arg(
                    "print.margin",
                    "margin",
                    &regional::decimal(self.settings.page.margin_mm, 1),
                ),
                enabled,
            ),
            Control::Sides => (
                fmt_arg(
                    "print.sides",
                    "sides",
                    sides_label(&self.settings.options.sides),
                ),
                enabled && has_printer,
            ),
            Control::Colour => (
                fmt_arg(
                    "print.colour",
                    "colour",
                    colour_label(&self.settings.options.color),
                ),
                enabled && has_printer,
            ),
            Control::PreviewPage => (
                loc::format(
                    "print.page",
                    &[
                        ("index", &regional::integer(self.preview_page + 1)),
                        ("count", &regional::integer(self.page_count.max(1))),
                    ],
                ),
                enabled && self.page_count > 1,
            ),
            // Cancel, Refresh, Print and Save as PDF are the dialog's buttons,
            // which `answers` describes.
            Control::Cancel | Control::Refresh | Control::Print | Control::SavePdf => {
                (String::new(), false)
            }
            Control::Pages => {
                let pages = self.numbers.pages.text().trim();
                let shown = if pages.is_empty() { tr("All") } else { pages };
                (
                    loc::format_with_detail("print.pages", &[("pages", shown)], "Pages", pages),
                    output,
                )
            }
            Control::Reverse => (
                fmt_arg(
                    "print.order",
                    "order",
                    tr(if self.settings.output.reverse {
                        "Last page first"
                    } else {
                        "First page first"
                    }),
                ),
                output,
            ),
            Control::PerSheet => (
                fmt_arg(
                    "print.per_sheet",
                    "count",
                    &regional::integer(self.settings.output.pages_per_sheet),
                ),
                output,
            ),
            Control::Scale => (
                fmt_arg(
                    "print.scale",
                    "scale",
                    &regional::decimal(self.settings.output.scale_percent, 0),
                ),
                output,
            ),
            Control::Collate => {
                let value = tr(match self.settings.output.collate {
                    None => "Printer default",
                    Some(true) => "On",
                    Some(false) => "Off",
                });
                (
                    fmt_arg("print.collate", "collate", value),
                    output && has_printer,
                )
            }
        }
    }
    fn labels(&self) -> Vec<(String, bool)> {
        Control::ALL
            .into_iter()
            .map(|control| self.setting_label(control))
            .collect()
    }
    /// The dialog's buttons, in the order [`BUTTONS`] names them.
    fn answers(&self) -> [dialog::Button<'static>; 4] {
        [
            dialog::Button::plain(if self.completed || self.uncertain {
                crate::localization::text("Close")
            } else {
                crate::localization::text("Cancel")
            })
            .enabled(!self.submitting || self.withdrawable()),
            dialog::Button::plain(crate::localization::text("Refresh"))
                .enabled(!self.busy() && !self.completed && !self.uncertain),
            // A PDF needs no printer, so finding printers holds it back no
            // more than the preview does. Where PDF saving could not be made
            // ready, the same button tries again; the reason stands above.
            match self.pdf_status() {
                PdfStatus::Preparing => {
                    dialog::Button::plain(crate::localization::text("Preparing PDF…"))
                        .enabled(false)
                }
                PdfStatus::Ready => {
                    dialog::Button::plain(crate::localization::text("Save as PDF…"))
                        .enabled(self.can_save_pdf() && self.pages_problem.is_none())
                }
                PdfStatus::Unavailable(_) => {
                    dialog::Button::plain(crate::localization::text("Save as PDF…"))
                        .enabled(!self.submitting && !self.completed && !self.uncertain)
                }
            },
            dialog::Button::primary(if self.completed {
                crate::localization::text("Done")
            } else {
                crate::localization::text("Print")
            })
            .enabled(
                self.completed
                    || !self.busy()
                        && !self.uncertain
                        && self.settings.ready()
                        && self.complaint.is_none()
                        && self.pages_problem.is_none(),
            ),
        ]
    }
    pub fn paint(&mut self, canvas: &mut Canvas) {
        self.refresh_language();
        if !self.active() {
            return;
        }
        self.sync_unedited_numbers();
        let Some(text) = &self.text else {
            return;
        };
        text.set_scale(canvas.scale());
        let (w, h) = canvas.size();
        let buttons = self.answers();
        let labels = self.labels();
        let style = DialogStyle::standard();
        let message = if self.choosing_pdf() {
            crate::localization::text(
                "Choose where to save the PDF in the file window that opened.",
            )
        } else {
            self.message.as_str()
        };
        let pages_problem = self.pages_problem.as_deref().map(crate::localization::text);
        let pdf_problem = match self.pdf_status() {
            PdfStatus::Unavailable(reason) => Some(crate::localization::format(
                "print.pdf.unavailable",
                &[("reason", &reason)],
            )),
            PdfStatus::Preparing | PdfStatus::Ready => None,
        };
        let spec = dialog::Spec::new(crate::localization::text("Print"), message, &buttons)
            .width(660)
            .content(dialog::Content::between(100, 320))
            .complaint(
                self.complaint
                    .as_deref()
                    .or(pages_problem)
                    .or_else(|| self.settings.problem())
                    .or(pdf_problem.as_deref()),
            )
            .focused(BUTTONS.iter().position(|id| *id == self.focus));
        self.placed = dialog::layout(Rect::new(0, 0, w, h), text, &spec, &style);
        dialog::paint(canvas, text, &self.placed, &spec, &style, |i| {
            ButtonState::from_pointer(
                buttons[i].enabled,
                self.hovered == Some(BUTTONS[i]),
                self.pressed == Some(BUTTONS[i]),
            )
        });
        let content = self.placed.content;
        let gap = theme::role_gap();
        let controls_width = (content.width * 3 / 5).max(0);
        let row_h = seeddesk_ui::appearance::metric(36);
        self.settings_area = Rect::new(
            content.x,
            content.y,
            (controls_width - gap).max(0),
            content.height,
        );
        let shown = i64::from(row_h) * SETTINGS.len() as i64;
        let range = (shown - i64::from(content.height)).max(0);
        self.settings_offset = self.settings_offset.clamp(0, range);
        let bar_width = if range > 0 {
            seeddesk_ui::appearance::metric(12)
        } else {
            0
        };
        self.scrollbar = crate::scrollbar::Scrollbar::vertical(
            Rect::new(
                self.settings_area.right() - bar_width,
                content.y,
                bar_width,
                content.height,
            ),
            shown,
            i64::from(content.height),
            self.settings_offset,
        );

        // Indexed by identity; the buttons have no row.
        self.rows = labels
            .into_iter()
            .enumerate()
            .map(|(id, (label, enabled))| {
                let area =
                    SETTINGS
                        .iter()
                        .position(|row| *row == id)
                        .map_or(Rect::EMPTY, |position| {
                            Rect::new(
                                content.x,
                                content.y + position as i32 * row_h - self.settings_offset as i32,
                                (controls_width - gap - bar_width).max(0),
                                row_h - gap,
                            )
                        });
                (area, label, enabled)
            })
            .collect();
        canvas.clipped(self.settings_area, |canvas| {
            for (i, (rect, label, enabled)) in self.rows.iter().enumerate() {
                if rect.is_empty() {
                    continue;
                }
                let Some(control) = Control::from_id(i) else {
                    continue;
                };
                self.paint_setting_row(canvas, text, control, *rect, label, *enabled);
            }
        });
        self.scrollbar
            .paint(canvas, crate::scrollbar::Look::standard());
        if let Some(preview) = &self.preview {
            let area = Rect::new(
                content.x + controls_width,
                content.y,
                content.width - controls_width,
                content.height,
            );
            self.paint_preview(canvas, text, area, preview);
        }
        if let Some(number) = self.number(self.focus) {
            if let (Some(note), Some(layout)) =
                (number.adjustment_note(), self.number_layout(self.focus))
            {
                crate::tooltip::lay_out(
                    text,
                    &crate::tooltip::Tip::words(note),
                    layout.frame,
                    Rect::new(0, 0, w, h),
                    crate::tooltip::Style::standard(),
                )
                .paint(canvas, text);
            }
        }
    }
    fn paint_setting_row(
        &self,
        canvas: &mut Canvas,
        text: &Text,
        control: Control,
        rect: Rect,
        label: &str,
        enabled: bool,
    ) {
        let id = control.id();
        match control {
            Control::Pages => {
                let (caption, frame) = self.number_areas(rect);
                let style = controls::FieldStyle::standard();
                text.draw_in(
                    canvas,
                    caption,
                    crate::text::Align::Left,
                    crate::localization::text("Pages"),
                    style.size,
                    theme::role_text(),
                );
                controls::styled_field_box(
                    canvas,
                    text,
                    frame,
                    Self::pages_content(frame),
                    &self.numbers.pages,
                    self.focus == PAGES && enabled,
                    crate::localization::text("All, or such as 1, 3-5"),
                    &style,
                );
            }
            Control::Orientation => {
                choice::segmented(
                    canvas,
                    text,
                    rect,
                    &[
                        crate::localization::text("Portrait"),
                        crate::localization::text("Landscape"),
                    ],
                    Some(usize::from(self.settings.page.landscape)),
                    |answer| {
                        ButtonState::from_pointer(
                            enabled,
                            self.orientation_hover == Some(answer),
                            self.orientation_press == Some(answer),
                        )
                    },
                    &choice::SegmentedStyle::standard().focused(self.focus == id),
                );
            }
            Control::Copies | Control::Margins | Control::Scale => {
                let Some(number) = self.number(id) else {
                    return;
                };
                let style = NumberStyle::standard();
                let (caption, frame) = self.number_areas(rect);
                text.draw_in(
                    canvas,
                    caption,
                    crate::text::Align::Left,
                    Self::number_caption(id),
                    style.field.size,
                    theme::role_text(),
                );
                let layout = number_field::Layout::new(frame, text, &number.format(), &style);
                number_field::paint(
                    canvas,
                    text,
                    &layout,
                    number,
                    number_field::Look {
                        enabled,
                        focused: self.focus == id,
                        hovered: self.number_hover.filter(|(r, _)| *r == id).map(|(_, p)| p),
                        pressed: self.number_press.filter(|(r, _)| *r == id).map(|(_, p)| p),
                    },
                    &style,
                );
            }
            _ => {
                controls::button(
                    canvas,
                    text,
                    rect,
                    label,
                    &ButtonStyle::standard(Look::Plain).focused(self.focus == id),
                    ButtonState::from_pointer(
                        enabled,
                        self.hovered == Some(id),
                        self.pressed == Some(id),
                    ),
                );
            }
        }
    }
    fn paint_preview(&self, canvas: &mut Canvas, text: &Text, area: Rect, preview: &Picture) {
        // The preview is one page of the document as it stands alone. What
        // the chosen pages, their order and the sheet layout make of it is
        // said in words under it rather than drawn as if it were a sheet.
        let size = theme::small_text_size();
        let line = seeddesk_ui::appearance::metric(18);
        let lines: Vec<String> = self
            .preview_notes()
            .iter()
            .flat_map(|note| crate::text::wrap(text, note, area.width, size))
            .collect();
        let height = (line * lines.len() as i32).min(area.height);
        let (picture, notes) = area.split_bottom(height);
        canvas.picture(
            picture.fitted(f64::from(preview.width()) / f64::from(preview.height())),
            preview,
        );
        for (index, words) in lines.iter().enumerate() {
            text.draw_in(
                canvas,
                Rect::new(notes.x, notes.y + index as i32 * line, notes.width, line),
                crate::text::Align::Left,
                words,
                size,
                theme::role_text_muted(),
            );
        }
    }
    fn number(&self, index: usize) -> Option<&NumberField> {
        match Control::from_id(index)? {
            Control::Copies => Some(&self.numbers.copies),
            Control::Margins => Some(&self.numbers.margin),
            Control::Scale => Some(&self.numbers.scale),
            _ => None,
        }
    }
    fn number_mut(&mut self, index: usize) -> Option<&mut NumberField> {
        match Control::from_id(index)? {
            Control::Copies => Some(&mut self.numbers.copies),
            Control::Margins => Some(&mut self.numbers.margin),
            Control::Scale => Some(&mut self.numbers.scale),
            _ => None,
        }
    }
    fn number_caption(index: usize) -> &'static str {
        let key = NUMBER_SPECS
            .into_iter()
            .find(|spec| spec.control.id() == index)
            .map_or("Margins", |spec| spec.caption);
        tr(key)
    }
    fn pages_content(frame: Rect) -> Rect {
        frame.inset_xy(seeddesk_ui::appearance::metric(8), 0)
    }
    fn pages_areas(&self) -> Option<(Rect, Rect)> {
        let row = self.rows.get(PAGES)?.0;
        if row.is_empty() {
            return None;
        }
        let frame = self.number_areas(row).1;
        Some((frame, Self::pages_content(frame)))
    }
    /// Read the pages as typed. Pages that read as pages are chosen at once;
    /// anything else is said, and the pages chosen before stay chosen.
    fn apply_pages(&mut self) {
        match PageSelection::parse(self.numbers.pages.text()) {
            Ok(selection) => {
                self.settings.output.selection = selection;
                self.pages_problem = None;
            }
            Err(problem) => self.pages_problem = Some(problem),
        }
    }
    /// What the preview leaves out, in words: which pages print, in what
    /// order, how many go on a sheet, and whether the page shown is one of
    /// them.
    fn preview_notes(&self) -> Vec<String> {
        if self.page_count == 0 {
            return Vec::new();
        }
        let output = &self.settings.output;
        let chosen = output.selection.count_in(self.page_count);
        if chosen == 0 {
            return vec![crate::localization::text(
                "None of the chosen pages are in this document.",
            )
            .to_owned()];
        }
        let mut notes = vec![crate::localization::format(
            if output.reverse {
                "print.output.pages.reversed"
            } else {
                "print.output.pages"
            },
            &[
                ("pages", &crate::regional::integer(chosen)),
                ("total", &crate::regional::integer(self.page_count)),
            ],
        )];
        let per_sheet = usize::from(output.pages_per_sheet.max(1));
        if per_sheet > 1 {
            notes.push(crate::localization::format(
                "print.output.sheets",
                &[
                    ("count", &crate::regional::integer(per_sheet)),
                    (
                        "sheets",
                        &crate::regional::integer(chosen.div_ceil(per_sheet)),
                    ),
                ],
            ));
        }
        if per_sheet > 1 || (output.scale_percent - 100.0).abs() > f64::EPSILON {
            notes.push(
                crate::localization::text(
                    "The preview shows one document page on its own, not the printed sheet.",
                )
                .to_owned(),
            );
        }
        if !output.selection.contains(self.preview_page + 1) {
            notes.push(crate::localization::format(
                "print.output.unprinted",
                &[("page", &crate::regional::integer(self.preview_page + 1))],
            ));
        }
        notes
    }
    fn number_areas(&self, row: Rect) -> (Rect, Rect) {
        row.split_left(seeddesk_ui::appearance::metric(76).min(row.width / 2))
    }
    fn number_layout(&self, index: usize) -> Option<number_field::Layout> {
        let number = self.number(index)?;
        let frame = self.number_areas(self.rows.get(index)?.0).1;
        Some(number_field::Layout::new(
            frame,
            self.text.as_ref()?,
            &number.format(),
            &NumberStyle::standard(),
        ))
    }
    fn orientation_at(&self, x: f64, y: f64) -> Option<usize> {
        if !self.settings_area.holds(x, y) {
            return None;
        }
        choice::segments(self.rows.get(Control::Orientation.id())?.0, 2)
            .iter()
            .position(|r| r.holds(x, y))
    }
    fn orient(&mut self, answer: usize) {
        self.orientation_chosen = true;
        if self.settings.page.landscape != (answer == 1) {
            self.settings.page.landscape = answer == 1;
            self.preview_dirty = true;
            self.clear_complaint();
        }
    }
    fn number_at(&self, x: f64, y: f64) -> Option<(usize, Part)> {
        if !self.settings_area.holds(x, y) {
            return None;
        }
        NUMBER_SPECS.into_iter().find_map(|spec| {
            let i = spec.control.id();
            self.number_layout(i)?.hit(x, y).map(|part| (i, part))
        })
    }
    fn editable(&self, index: usize) -> bool {
        Control::from_id(index).is_some_and(|control| self.setting_label(control).1)
    }
    fn target_enabled(&self, index: usize) -> bool {
        match BUTTONS.iter().position(|id| *id == index) {
            Some(at) => self.answers()[at].enabled,
            None => self.editable(index),
        }
    }
    fn sync_numbers(&mut self) {
        let max = self
            .settings
            .printer()
            .map_or(99, |p| p.max_copies.clamp(1, 99));
        self.numbers
            .copies
            .set_range(crate::slider::Range::new(1.0, f64::from(max)).stepped(1.0));
        self.numbers
            .copies
            .set_value(f64::from(self.settings.options.copies));
        self.numbers.margin.set_value(self.settings.page.margin_mm);
        self.numbers
            .scale
            .set_value(self.settings.output.scale_percent);
    }
    fn sync_unedited_numbers(&mut self) {
        let max = f64::from(
            self.settings
                .printer()
                .map_or(99, |p| p.max_copies.clamp(1, 99)),
        );
        if self.numbers.copies.range().high != max {
            self.numbers
                .copies
                .set_range(crate::slider::Range::new(1.0, max).stepped(1.0));
        }
        sync_unedited(
            &mut self.numbers.copies,
            f64::from(self.settings.options.copies),
        );
        sync_unedited(&mut self.numbers.margin, self.settings.page.margin_mm);
        sync_unedited(&mut self.numbers.scale, self.settings.output.scale_percent);
    }
    fn take_number(&mut self, index: usize) {
        match Control::from_id(index) {
            Some(Control::Copies) => {
                self.settings.options.copies = self.numbers.copies.value() as u32
            }
            Some(Control::Margins) => {
                self.settings.page.margin_mm = self.numbers.margin.value();
                self.preview_dirty = true;
            }
            // The preview is one page alone, which no scale changes.
            Some(Control::Scale) => self.settings.output.scale_percent = self.numbers.scale.value(),
            _ => {}
        }
        self.clear_complaint();
    }
    fn commit_numbers(&mut self) {
        for spec in NUMBER_SPECS {
            let index = spec.control.id();
            if self.number_mut(index).unwrap().commit() {
                self.take_number(index);
            }
        }
    }
    fn at(&self, x: f64, y: f64) -> Option<usize> {
        self.rows
            .iter()
            .position(|(r, _, _)| self.settings_area.holds(x, y) && r.holds(x, y))
            .or_else(|| {
                self.placed
                    .button_at(x, y)
                    .and_then(|i| BUTTONS.get(i).copied())
            })
    }
    pub fn pointer(&mut self, event: &PointerEvent) -> bool {
        if !self.active() {
            return false;
        }
        let (x, y) = event.position;
        self.number_hover = self.number_at(x, y);
        self.orientation_hover = self.orientation_at(x, y);
        if let PointerEventKind::Press { button, .. } = event.kind {
            if button == BTN_LEFT {
                self.commit_numbers();
                let orientation = Control::Orientation.id();
                if self.editable(orientation) {
                    if let Some(answer) = self.orientation_hover {
                        self.focus = orientation;
                        self.orientation_press = Some(answer);
                        self.pressed = None;
                        return true;
                    }
                }
                if let Some((index, part)) = self.number_hover.filter(|(i, _)| self.editable(*i)) {
                    self.focus = index;
                    self.number_press = Some((index, part));
                    self.pressed = None;
                    return part != Part::Text;
                }
                if self.editable(PAGES)
                    && self.settings_area.holds(x, y)
                    && self
                        .pages_areas()
                        .is_some_and(|(frame, _)| frame.holds(x, y))
                {
                    self.focus = PAGES;
                    self.pages_press = true;
                    self.pressed = None;
                    return false;
                }
            }
        }
        if let PointerEventKind::Release { button, .. } = event.kind {
            if button == BTN_LEFT {
                if let Some(answer) = self.orientation_press.take() {
                    if self.orientation_hover == Some(answer)
                        && self.editable(Control::Orientation.id())
                    {
                        self.orient(answer);
                    }
                    return true;
                }
                if std::mem::take(&mut self.pages_press) {
                    return false;
                }
                if let Some((index, part)) = self.number_press.take() {
                    if part == Part::Text {
                        return false;
                    }
                    if self.number_hover == Some((index, part)) && self.editable(index) {
                        self.number_mut(index).unwrap().press(part);
                        self.take_number(index);
                    }
                    return true;
                }
            }
        }
        if matches!(
            event.kind,
            PointerEventKind::Motion { .. } | PointerEventKind::Enter { .. }
        ) && (self.pages_press
            || self
                .number_press
                .is_some_and(|(_, part)| part == Part::Text))
        {
            return false;
        }
        if let PointerEventKind::Axis { vertical, .. } = event.kind {
            if let Some((index, _)) = self.number_hover.filter(|(i, _)| self.editable(*i)) {
                let notches = if vertical.discrete != 0 {
                    vertical.discrete
                } else {
                    (vertical.absolute / 15.0).round() as i32
                };
                self.number_mut(index).unwrap().wheel(notches);
                self.take_number(index);
                return true;
            }
        }
        match event.kind {
            PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                if let Some(hold) = self.scroll_hold {
                    self.settings_offset = hold.offset(self.scrollbar, x, y);
                }
                self.hovered = self.at(x, y)
            }
            PointerEventKind::Leave { .. } => {
                self.hovered = None;
                self.pressed = None;
                self.scroll_hold = None;
                self.number_press = None;
                self.orientation_press = None;
                self.pages_press = false;
            }
            PointerEventKind::Press { button, .. } if button == BTN_LEFT => {
                self.hovered = self.at(x, y);
                self.pressed = self.hovered.filter(|index| self.target_enabled(*index));
                if let Some(press) = self.scrollbar.press(x, y) {
                    self.scroll_hold = Some(press.hold);
                    if let Some(offset) = press.offset {
                        self.settings_offset = offset;
                    }
                    self.pressed = None;
                }
            }
            PointerEventKind::Release { button, .. } if button == BTN_LEFT => {
                let at = self.at(x, y);
                if at == self.pressed {
                    if let Some(i) = at {
                        self.commit_numbers();
                        self.focus = i;
                        self.activate(i, 1);
                    }
                }
                self.pressed = None;
                self.scroll_hold = None;
            }
            PointerEventKind::Axis { vertical, .. } if self.settings_area.holds(x, y) => {
                let amount = if vertical.discrete != 0 {
                    f64::from(vertical.discrete) * 36.0
                } else {
                    vertical.absolute
                };
                self.settings_offset =
                    (self.settings_offset + amount.round() as i64).clamp(0, self.scrollbar.range());
            }
            _ => {}
        }
        true
    }
    /// Commands for the print dialog, with the same live state as its controls.
    pub fn commands(&self) -> crate::commands::Table<u32> {
        use crate::commands::{Command, KeyName, Shortcut, Table, PRINT_DIALOG_START};
        use crate::icon::Common;
        if !self.active() {
            return Table::default();
        }
        let mut rows = self.labels();
        for (id, button) in BUTTONS.into_iter().zip(self.answers()) {
            rows[id] = (button.label.to_owned(), button.enabled);
        }
        let group = crate::localization::text("Printing");
        let mut entries: Vec<_> = Control::ALL
            .into_iter()
            .zip(rows)
            .map(|(control, (label, enabled))| {
                Command::new(
                    PRINT_DIALOG_START + control.id() as u32,
                    label,
                    control.command_icon(),
                )
                .enabled(enabled)
                .group(group)
            })
            .collect();
        let aliases = |key| {
            (0..16).map(move |bits| Shortcut {
                key: KeyName::Named(key),
                control: bits & 1 != 0,
                shift: bits & 2 != 0,
                alt: bits & 4 != 0,
                logo: bits & 8 != 0,
                any_modifiers: false,
            })
        };
        let focus = self.focus.min(TARGETS - 1);
        let number = self.number(focus).is_some() && self.editable(focus);
        // The pages field keeps Space and the arrows for its own words.
        let typing = focus == PAGES && self.editable(focus);
        if number {
            // Ctrl+Enter still submits, while Enter commits this field.
            let mut keep = Command::new(
                PRINT_DIALOG_START + 128,
                crate::localization::text("Keep number"),
                Common::Save,
            )
            .group(group);
            keep.shortcuts = aliases(keys::Key::Enter).filter(|s| !s.control).collect();
            entries.extend([
                keep,
                Command::new(
                    PRINT_DIALOG_START + 129,
                    crate::localization::text("Cancel number change"),
                    Common::Undo,
                )
                .group(group)
                .shortcut(Shortcut::named(keys::Key::Escape).any_modifiers()),
            ]);
        } else {
            entries[CANCEL].shortcuts.extend(aliases(keys::Key::Escape));
        }
        entries[PRINT]
            .shortcuts
            .extend(aliases(keys::Key::Enter).filter(|s| s.control));
        if !number && !typing {
            entries[focus]
                .shortcuts
                .extend(aliases(keys::Key::Enter).filter(|s| !s.control));
            for key in [keys::Key::Space, keys::Key::Right, keys::Key::Down] {
                entries[focus].shortcuts.extend(aliases(key));
            }
        }
        let mut previous = entries[focus].clone();
        previous.action += 64;
        previous.name = crate::localization::format_with_detail(
            "print.previous",
            &[("value", &previous.name)],
            "Previous",
            &previous.name,
        );
        previous.shortcuts.clear();
        if !number && !typing {
            for key in [keys::Key::Left, keys::Key::Up] {
                previous.shortcuts.extend(aliases(key));
            }
        }
        entries.push(previous);
        Table::new(entries)
    }
    /// Handle only ids reserved for this flow; app ids remain app-owned.
    pub fn window_command(&mut self, action: u32) -> Option<bool> {
        let id = action.checked_sub(crate::commands::PRINT_DIALOG_START)?;
        if id > 129 {
            return None;
        }
        let enabled = self.commands().get(action).is_some_and(|c| c.enabled);
        if enabled {
            match id {
                128 => self.commit_numbers(),
                129 => {
                    let focus = self.focus;
                    if !self.number_mut(focus).unwrap().revert() {
                        self.dismiss();
                    }
                }
                _ => self.activate((id % 64) as usize, if id >= 64 { -1 } else { 1 }),
            }
        }
        Some(enabled)
    }
    pub fn key(&mut self, key: &Key<'_>) -> bool {
        if !self.active() {
            return false;
        }
        if !key.acts() {
            return true;
        }
        if let Some((pressed, typed)) = key.pressed() {
            let orientation = Control::Orientation.id();
            if self.focus == orientation && self.editable(orientation) {
                if let Some(answer) = choice::key(
                    pressed,
                    typed.as_deref(),
                    Some(usize::from(self.settings.page.landscape)),
                    2,
                ) {
                    self.orient(answer);
                    return true;
                }
            }
            if self.number(self.focus).is_some() && self.editable(self.focus) {
                let index = self.focus;
                if self.number_mut(index).unwrap().key(pressed).is_some() {
                    self.take_number(index);
                    return true;
                }
                if !matches!(
                    pressed,
                    keys::Key::Escape | keys::Key::Enter | keys::Key::Tab
                ) {
                    return false;
                }
            }
            if self.focus == PAGES
                && self.editable(PAGES)
                && !matches!(
                    pressed,
                    keys::Key::Escape | keys::Key::Enter | keys::Key::Tab
                )
            {
                return false;
            }
        }
        if key.press().named == Some(keys::Key::Tab) {
            self.commit_numbers();
            let order: Vec<usize> = SETTINGS.into_iter().chain(BUTTONS).collect();
            let at = order.iter().position(|id| *id == self.focus).unwrap_or(0);
            let step = if key.modifiers.shift {
                order.len() - 1
            } else {
                1
            };
            self.focus = order[(at + step) % order.len()];
            self.reveal_focus();
        } else if let Some(entry) = self.commands().matching(&key.press(), key.keysym()) {
            if !key.repeat
                || matches!(
                    key.press().named,
                    Some(keys::Key::Up | keys::Key::Down | keys::Key::Left | keys::Key::Right)
                )
            {
                self.window_command(entry.action);
            }
        }
        true
    }
    fn reveal_focus(&mut self) {
        if let Some(position) = SETTINGS.iter().position(|id| *id == self.focus) {
            let row_h = i64::from(seeddesk_ui::appearance::metric(36));
            let top = position as i64 * row_h;
            let bottom = top + row_h;
            if top < self.settings_offset {
                self.settings_offset = top;
            }
            if bottom > self.settings_offset + i64::from(self.settings_area.height) {
                self.settings_offset = bottom - i64::from(self.settings_area.height);
            }
            self.settings_offset = self.settings_offset.clamp(0, self.scrollbar.range());
        }
    }
    fn activate(&mut self, index: usize, step: isize) {
        let Some(control) = Control::from_id(index) else {
            return;
        };
        if control == Control::Cancel {
            self.dismiss();
            return;
        }
        // A PDF and what happens to the pages need no printer, so finding
        // printers or drawing the preview holds neither back.
        if control == Control::SavePdf {
            self.commit_numbers();
            match self.pdf_status() {
                PdfStatus::Ready if self.pages_problem.is_none() => {
                    self.choose_pdf();
                }
                PdfStatus::Unavailable(_) => {
                    self.retry_pdf();
                }
                PdfStatus::Ready | PdfStatus::Preparing => {}
            }
            return;
        }
        if control.is_output() {
            if self.editable(index) {
                self.change_output(control, step);
            }
            return;
        }
        if self.busy() || self.uncertain {
            return;
        }
        if control == Control::Print {
            if self.pages_problem.is_some() && !self.completed {
                return;
            }
            if self.completed {
                self.dismiss();
            } else {
                self.submit();
            }
            return;
        }
        if self.completed {
            return;
        }
        if control == Control::Refresh {
            self.refresh();
            return;
        }
        if !self.editable(index) {
            return;
        }
        match control {
            Control::Printer => {
                self.settings.choose(cycle_index(
                    self.settings.selected,
                    self.settings.printers.len(),
                    step,
                ));
                self.sync_numbers();
            }
            Control::Copies | Control::Margins => {
                let number = self.number_mut(index).unwrap();
                number.step(step as f64 * number.steps().fine);
                self.take_number(index);
            }
            Control::Paper => {
                if let Some(p) = self.settings.printer() {
                    let media: Vec<String> = p
                        .media
                        .iter()
                        .filter(|s| seeddesk_printing::media_size(s).is_some())
                        .cloned()
                        .collect();
                    if let Some(chosen) = cycle_choice(&media, &self.settings.options.media, step) {
                        let (w, h) = seeddesk_printing::media_size(&chosen).unwrap();
                        self.settings.options.media = chosen;
                        self.settings.page.width_mm = w;
                        self.settings.page.height_mm = h;
                    }
                }
            }
            Control::Orientation => self.orient(usize::from(!self.settings.page.landscape)),
            Control::Sides => {
                if let Some(chosen) = self
                    .settings
                    .printer()
                    .and_then(|p| cycle_choice(&p.sides, &self.settings.options.sides, step))
                {
                    self.settings.options.sides = chosen;
                }
            }
            Control::Colour => {
                if let Some(chosen) = self
                    .settings
                    .printer()
                    .and_then(|p| cycle_choice(&p.color, &self.settings.options.color, step))
                {
                    self.settings.options.color = chosen;
                }
            }
            Control::PreviewPage => {
                self.preview_page = cycle_index(self.preview_page, self.page_count, step);
            }
            _ => {}
        }
        self.preview_dirty |= control != Control::Copies;
        self.clear_complaint();
    }
    /// Step one of the settings of what happens to the pages. None of them
    /// changes the one page the preview shows, so none draws it again.
    fn change_output(&mut self, control: Control, step: isize) {
        let output = &mut self.settings.output;
        match control {
            Control::Pages => self.focus = PAGES,
            Control::Reverse => output.reverse = !output.reverse,
            Control::PerSheet => {
                if let Some(chosen) =
                    cycle_choice(&PER_SHEET_CHOICES, &output.pages_per_sheet, step)
                {
                    output.pages_per_sheet = chosen;
                }
            }
            Control::Scale => {
                let number = &mut self.numbers.scale;
                number.step(step as f64 * number.steps().fine);
                self.take_number(Control::Scale.id());
            }
            Control::Collate => {
                if let Some(chosen) = cycle_choice(&COLLATE_CHOICES, &output.collate, step) {
                    output.collate = chosen;
                }
            }
            _ => {}
        }
    }
    pub fn inspect(&self, x: f64, y: f64) -> Option<WidgetInspectionPayload> {
        if !self.active() {
            return None;
        }
        let sources = [
            widget_source!(Definition),
            widget_source!(Draw),
            widget_source!(HitTest),
            widget_source!(Action),
        ];
        let mut nodes = Hierarchy::new();
        let buttons = self.answers();
        let spec = dialog::Spec::new(crate::localization::text("Print"), &self.message, &buttons);
        if !dialog::inspect(&mut nodes, &self.placed, &spec, x, y, &sources, &sources) {
            if let Some(index) = self.at(x, y).filter(|i| !BUTTONS.contains(i)) {
                let control = Control::from_id(index)?;
                let (row, label, enabled) = &self.rows[index];
                let clip = |r: Rect| r.intersect(self.settings_area);
                match control {
                    Control::Pages => {
                        let (frame, _) = self.pages_areas()?;
                        nodes.push_rect(label, "text-field", *enabled, clip(frame), &sources);
                    }
                    Control::Orientation => {
                        let choice_sources = [sources[0], choice::DRAW, sources[2], sources[3]];
                        nodes.push_rect(
                            crate::localization::text("Orientation"),
                            choice::GROUP_ROLE,
                            false,
                            clip(*row),
                            &choice_sources,
                        );
                        let answer = self.orientation_at(x, y)?;
                        let label = crate::localization::text(if answer == 0 {
                            "Portrait"
                        } else {
                            "Landscape"
                        });
                        nodes.push_rect(
                            label,
                            choice::ROLE,
                            *enabled,
                            clip(choice::segments(*row, 2)[answer]),
                            &choice_sources,
                        );
                    }
                    Control::Copies | Control::Margins | Control::Scale => {
                        let number = self.number(index)?;
                        let placed = self.number_layout(index)?;
                        if let Some(part) = placed.hit(x, y) {
                            let number_sources =
                                [sources[0], number_field::DRAW, sources[2], sources[3]];
                            nodes.push_rect(
                                label,
                                number_field::ROLE,
                                *enabled,
                                clip(placed.frame),
                                &number_sources,
                            );
                            if part != Part::Text {
                                let (caption, area) = if part == Part::Up {
                                    (number_field::UP_LABEL, placed.up)
                                } else {
                                    (number_field::DOWN_LABEL, placed.down)
                                };
                                nodes.push_rect(
                                    caption,
                                    number_field::ARROW_ROLE,
                                    *enabled && number.can_step(part),
                                    clip(area),
                                    &number_sources,
                                );
                            }
                        } else {
                            nodes.push_rect(
                                Self::number_caption(index),
                                "text",
                                false,
                                clip(self.number_areas(*row).0),
                                &sources,
                            );
                        }
                    }
                    _ => nodes.push_rect(label, "button", *enabled, clip(*row), &sources),
                }
            }
        }
        nodes.finish(x, y)
    }
    pub fn inventory(&self, max_nodes: u32) -> seeddesk_app_ui::inventory::Inventory {
        let clip = |r: Rect| r.intersect(self.settings_area);
        let orientation_id = Control::Orientation.id();
        let areas = self
            .rows
            .iter()
            .map(|(r, _, _)| clip(*r))
            .chain(self.placed.buttons.iter().copied())
            .chain(
                NUMBER_SPECS
                    .into_iter()
                    .filter_map(|s| self.number_layout(s.control.id()))
                    .flat_map(|p| [p.frame, p.up, p.down])
                    .map(clip),
            )
            .chain(
                self.rows
                    .get(orientation_id)
                    .into_iter()
                    .flat_map(|(r, _, _)| choice::segments(*r, 2))
                    .map(clip),
            );
        let points = areas
            .filter(|r| !r.is_empty())
            .map(|r| (f64::from(r.centre_x()), f64::from(r.centre_y())));
        let mut inventory = seeddesk_app_ui::inventory::collect(
            crate::widget::build_id(),
            max_nodes,
            points,
            |x, y| self.inspect(x, y),
            &[],
            |node| {
                if node.role == choice::ROLE {
                    if let Some((row, _, enabled)) = self.rows.get(orientation_id) {
                        for (answer, area) in choice::segments(*row, 2).into_iter().enumerate() {
                            if region_is_rect(&node.region, clip(area)) {
                                return choice::interaction(
                                    self.settings.page.landscape == (answer == 1),
                                    *enabled,
                                    Some(self.focus == orientation_id),
                                )
                                .into();
                            }
                        }
                    }
                }
                for spec in NUMBER_SPECS {
                    let index = spec.control.id();
                    let Some(placed) = self.number_layout(index) else {
                        continue;
                    };
                    let number = self.number(index).unwrap();
                    let enabled = self.editable(index);
                    if node.role == number_field::ROLE
                        && region_is_rect(&node.region, clip(placed.frame))
                    {
                        return number_field::interaction(enabled, Some(self.focus == index))
                            .into();
                    }
                    for (part, area) in [(Part::Up, placed.up), (Part::Down, placed.down)] {
                        if node.role == number_field::ARROW_ROLE
                            && region_is_rect(&node.region, clip(area))
                        {
                            return number_field::arrow_interaction(number, part, enabled).into();
                        }
                    }
                }
                node.interaction()
            },
        );
        let pages = self.pages_areas().map(|(frame, _)| clip(frame));
        for node in &mut inventory.nodes {
            if node.role == "text-field"
                && pages.is_some_and(|area| region_is_rect(&node.region, area))
            {
                node.control_id = Some("print.pages".into());
                node.value = to_inventory_value(self.numbers.pages.inventory_value());
            }
            for spec in NUMBER_SPECS {
                let index = spec.control.id();
                if let Some(placed) = self.number_layout(index) {
                    if node.role == number_field::ROLE
                        && region_is_rect(&node.region, clip(placed.frame))
                    {
                        node.control_id = Some(spec.control_id.into());
                        node.value =
                            to_inventory_value(self.number(index).unwrap().inventory_value());
                    }
                }
            }
        }
        inventory
    }
}

/// Single shell host keeps async pastes tied to the field and selection that requested them.
pub enum Fields<'a, H> {
    App(H),
    Print(&'a mut Flow),
}
impl<H: Host> Fields<'_, H> {
    fn host(&self) -> &dyn Host {
        match self {
            Self::App(host) => host,
            Self::Print(flow) => &**flow,
        }
    }
    fn host_mut(&mut self) -> &mut dyn Host {
        match self {
            Self::App(host) => host,
            Self::Print(flow) => &mut **flow,
        }
    }
}
impl<H: Host> Host for Fields<'_, H> {
    fn text_field(&self) -> Option<View<'_>> {
        self.host().text_field()
    }
    fn text_field_mut(&mut self) -> Option<&mut crate::field::Field> {
        self.host_mut().text_field_mut()
    }
    fn focus_text_field_at(&mut self, x: f64, y: f64) -> bool {
        self.host_mut().focus_text_field_at(x, y)
    }
    fn text_field_changed(&mut self) {
        self.host_mut().text_field_changed();
    }
    fn copy_field_text(&self) -> Option<String> {
        self.host().copy_field_text()
    }
    fn select_cut(&mut self) {
        self.host_mut().select_cut();
    }
    fn insert_field_text(&mut self, text: &str) -> bool {
        self.host_mut().insert_field_text(text)
    }
    fn paste_field_text(&mut self, text: &str) -> bool {
        self.host_mut().paste_field_text(text)
    }
    fn text_field_paste_failed(&mut self, failure: seeddesk_app_ui::clipboard::PasteFailure) {
        self.host_mut().text_field_paste_failed(failure);
    }
    fn refused_sensitive_copy(&mut self) {
        self.host_mut().refused_sensitive_copy();
    }
    fn prepare_text_key(&mut self) {
        self.host_mut().prepare_text_key();
    }
    fn pointer_blocked_at(&self, x: f64, y: f64) -> bool {
        self.host().pointer_blocked_at(x, y)
    }
}
impl Host for Flow {
    fn text_field(&self) -> Option<View<'_>> {
        if !self.active() || !self.editable(self.focus) {
            return None;
        }
        if self.focus == PAGES {
            return Some(View {
                field: &self.numbers.pages,
                text: self.text.as_ref()?,
                area: self.pages_areas()?.1.intersect(self.settings_area),
                size: controls::FieldStyle::standard().size,
            });
        }
        Some(View {
            field: self.number(self.focus)?.field(),
            text: self.text.as_ref()?,
            area: self
                .number_layout(self.focus)?
                .content
                .intersect(self.settings_area),
            size: NumberStyle::standard().field.size,
        })
    }
    fn text_field_mut(&mut self) -> Option<&mut crate::field::Field> {
        if !self.active() || !self.editable(self.focus) {
            return None;
        }
        if self.focus == PAGES {
            return Some(&mut self.numbers.pages);
        }
        self.number_mut(self.focus).map(NumberField::field_mut)
    }
    fn text_field_changed(&mut self) {
        if self.focus == PAGES {
            self.apply_pages();
        }
    }
    fn focus_text_field_at(&mut self, x: f64, y: f64) -> bool {
        if self.editable(PAGES)
            && self.settings_area.holds(x, y)
            && self
                .pages_areas()
                .is_some_and(|(_, content)| content.holds(x, y))
        {
            self.commit_numbers();
            self.focus = PAGES;
            return true;
        }
        if let Some((index, Part::Text)) = self.number_at(x, y).filter(|(i, _)| self.editable(*i)) {
            self.commit_numbers();
            self.focus = index;
            return true;
        }
        false
    }
    fn insert_field_text(&mut self, text: &str) -> bool {
        if !self.active() || !self.editable(self.focus) {
            return false;
        }
        if self.focus == PAGES {
            let inserted = self.numbers.pages.insert(text);
            if inserted {
                self.apply_pages();
            }
            return inserted;
        }
        self.number_mut(self.focus)
            .is_some_and(|number| number.insert(text))
    }
}

pub fn inspect_or<T: serde::Serialize>(
    flow: &Flow,
    x: f64,
    y: f64,
    app: impl FnOnce() -> Option<T>,
) -> Option<serde_json::Value> {
    if flow.active() {
        flow.inspect(x, y)
            .and_then(|p| serde_json::to_value(p).ok())
    } else {
        app().and_then(|p| serde_json::to_value(p).ok())
    }
}
#[derive(serde::Serialize)]
#[serde(transparent)]
pub struct Inventory {
    value: serde_json::Value,
    #[serde(skip)]
    available: bool,
}
impl seeddesk_app_ui::inventory::InventoryAnswer for Inventory {
    fn is_available(&self) -> bool {
        self.available
    }
}
fn into_inventory<T: seeddesk_app_ui::inventory::InventoryAnswer>(value: T) -> Inventory {
    let available = value.is_available();
    Inventory {
        value: serde_json::to_value(value).unwrap_or_default(),
        available,
    }
}
pub fn inventory_or<T: seeddesk_app_ui::inventory::InventoryAnswer>(
    flow: &Flow,
    max_nodes: u32,
    app: impl FnOnce() -> T,
) -> Inventory {
    if flow.active() {
        into_inventory(flow.inventory(max_nodes))
    } else {
        into_inventory(app())
    }
}

/// Capture only the app's document, plot or scene, using its existing painter.
pub fn capture(width: i32, height: i32, draw: impl FnOnce(&mut Canvas)) -> Option<Picture> {
    if width <= 0 || height <= 0 || i64::from(width) * i64::from(height) > 16_777_216 {
        return None;
    }
    let mut pixels = vec![255; width as usize * height as usize * 4];
    draw(&mut Canvas::new(&mut pixels, width, height, 1));
    Picture::new(
        width,
        height,
        pixels
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .map(u32::from_ne_bytes)
            .collect(),
    )
}
pub use seeddesk_ui::appearance::icon_set::PrinterIcon;
pub fn icon(canvas: &mut Canvas, area: Rect, ink: u32) {
    crate::icon::draw(canvas, area, &PrinterIcon, ink);
}

pub fn sides_label(value: &str) -> &str {
    match value {
        "one-sided" => crate::localization::text("One-sided"),
        "two-sided-long-edge" => crate::localization::text("Two-sided, long edge"),
        "two-sided-short-edge" => crate::localization::text("Two-sided, short edge"),
        "" => crate::localization::text("Printer default"),
        _ => value,
    }
}
pub fn colour_label(value: &str) -> &str {
    match value {
        "color" => crate::localization::text("Color"),
        "monochrome" => crate::localization::text("Black and white"),
        "auto" => crate::localization::text("Automatic"),
        "bi-level" => crate::localization::text("Black and white, no gray"),
        "" => crate::localization::text("Printer default"),
        _ => value,
    }
}
pub fn paper_label(value: &str) -> String {
    if value.is_empty() {
        crate::localization::text("Printer default").into()
    } else {
        seeddesk_printing::paper_label(value)
    }
}

/// Complete UI explanation for a typed service failure. Diagnostic Display stays fixed.
pub fn error_message(error: &Error) -> crate::regional::OwnedMessage {
    crate::localization::owned(
        match error {
            Error::Unavailable => "print.error.Unavailable",
            Error::DocumentRead => "print.error.DocumentRead",
            Error::DocumentStorage => "print.error.DocumentStorage",
            Error::DocumentSpace => "print.error.DocumentSpace",
            Error::DocumentTimeout => "print.error.DocumentTimeout",
            Error::Invalid => "print.error.Invalid",
            Error::Unauthorized => "print.error.Unauthorized",
            Error::Unsupported => "print.error.Unsupported",
            Error::Gone => "print.error.Gone",
            Error::Refused => "print.error.Refused",
            Error::Cancelled => "print.error.Cancelled",
            Error::Uncertain => "print.error.Uncertain",
        },
        &[],
        None,
    )
}

/// Select a complete catalog message from typed producer data, never from a caption.
pub fn state_message(
    presentation: &seeddesk_printing::StatePresentation,
) -> crate::regional::OwnedMessage {
    use seeddesk_printing::{StateBase, StateReason};
    macro_rules! state_reason_keys {
        ($base:literal, $reason:expr) => {
            match $reason {
                None => concat!("print.state.", $base),
                Some(StateReason::Offline) => concat!("print.state.", $base, ".Offline"),
                Some(StateReason::Authentication) => {
                    concat!("print.state.", $base, ".Authentication")
                }
                Some(StateReason::PaperEmpty) => concat!("print.state.", $base, ".PaperEmpty"),
                Some(StateReason::PaperJam) => concat!("print.state.", $base, ".PaperJam"),
                Some(StateReason::SupplyEmpty) => concat!("print.state.", $base, ".SupplyEmpty"),
                Some(StateReason::Unsupported) => concat!("print.state.", $base, ".Unsupported"),
                Some(StateReason::Resume) => concat!("print.state.", $base, ".Resume"),
                Some(StateReason::Failed) => concat!("print.state.", $base, ".Failed"),
            }
        };
    }
    let key = match presentation.base {
        StateBase::Ready => state_reason_keys!("Ready", presentation.reason),
        StateBase::Queued => state_reason_keys!("Queued", presentation.reason),
        StateBase::Held => state_reason_keys!("Held", presentation.reason),
        StateBase::Printing => state_reason_keys!("Printing", presentation.reason),
        StateBase::Stopped => state_reason_keys!("Stopped", presentation.reason),
        StateBase::QueueStopped => state_reason_keys!("QueueStopped", presentation.reason),
        StateBase::Cancelled => state_reason_keys!("Cancelled", presentation.reason),
        StateBase::Failed => state_reason_keys!("Failed", presentation.reason),
        StateBase::Completed => state_reason_keys!("Completed", presentation.reason),
        StateBase::Unavailable => state_reason_keys!("Unavailable", presentation.reason),
    };
    crate::localization::owned(key, &[], None)
}
fn render_state(
    presentation: Option<&seeddesk_printing::StatePresentation>,
    fallback: &str,
) -> String {
    presentation
        .and_then(|state| crate::regional::render_message(&state_message(state)).ok())
        .unwrap_or_else(|| fallback.to_owned())
}
/// Older or external payloads keep their full raw state text.
pub fn printer_state(printer: &Printer) -> String {
    render_state(printer.state_presentation.as_ref(), &printer.state)
}
pub fn job_state(job: &seeddesk_printing::Job) -> String {
    render_state(job.state_presentation.as_ref(), &job.state)
}

pub fn printer_state_message(printer: &Printer) -> Option<crate::regional::OwnedMessage> {
    printer.state_presentation.as_ref().map(state_message)
}
pub fn job_state_message(job: &seeddesk_printing::Job) -> Option<crate::regional::OwnedMessage> {
    job.state_presentation.as_ref().map(state_message)
}
