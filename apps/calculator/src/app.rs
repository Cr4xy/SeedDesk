//! Window state is derived purely from the typed line; pending edits keep the prior answer visible
//! as stale and disable copy/record. Plot view refits only when the drawing kind changes (e.g.
//! `2+2` to `x^2+y^2=9`), keeping user pan/zoom across `x^2` to `x^3`.

use crate::work::{Executor, Job, Result as WorkResult};
use seeddesk_app_documents::document::question::{Choice, Outcome as QuestionOutcome, Question};
use seeddesk_app_drawing::widget_source;
use seeddesk_app_widgets::chart::zoom;
use seeddesk_app_widgets::controls::{self, Look};
use seeddesk_app_widgets::field_input::{self, Host};
use seeddesk_app_widgets::keys::Key as ListKey;
use seeddesk_app_widgets::scroll_view::{Extent, ScrollView, Wheel};
use seeddesk_app_widgets::slider;
use seeddesk_app_widgets::split_pane::{Kept, Orientation, SplitPane};
use seeddesk_app_widgets::zoom_pan::{Command, Fit, Placed, ZoomPan};
use seeddesk_app_window::shell::{Pinch, PointerEventKind, BTN_LEFT, BTN_MIDDLE};
use seeddesk_ui::{ButtonInteraction, ButtonState, TextFieldModifiers};
use std::cell::Cell;
use std::sync::Arc;

use crate::analysis::{Analysis, Drawing, Outcome};
use crate::camera::{self, Shown};
use crate::eval::Angle;
use crate::expr::Definition;
use crate::field::Field;
use crate::geom::{whole_pixel, Rect};
use crate::keypad::{self, Action};
use crate::layout::{self, Layout};
use crate::orbit::Orbit;
use crate::plot::{self, Backdrop};
use crate::scrub;
use crate::tape::Tape;
use crate::text::Text;
use crate::theme;
use seeddesk_app_drawing::widget::WidgetSource;

/// How far, in logical pixels each way, the pointer may move between going
/// down on the plot and coming up and still have clicked rather than dragged.
const CLICK_SLACK: i32 = 3;

/// What a copy puts on the clipboard.
#[derive(Debug, PartialEq)]
pub enum Copy {
    Text(String),
    /// Every value of a list answer, written out away from the window's
    /// thread: there can be a million of them.
    List(crate::analysis::Listed),
}

#[cfg(test)]
impl Copy {
    pub fn written(self) -> String {
        match self {
            Self::Text(text) => text,
            Self::List(values) => values.copied(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub input: String,
    /// The fixed copy of the answer, or nothing for a list, whose values its
    /// `history_value` keeps and a copy writes out ([`Copy::List`]).
    pub answer: String,
    /// The regional screen text; `answer` is the fixed copy/history value.
    pub display_answer: Option<String>,
    pub display_message: Option<seeddesk_app_services::regional::OwnedMessage>,
    pub display_detail: Option<String>,
    pub history_value: Option<crate::analysis::HistoryValue>,
}

impl PartialEq for Entry {
    fn eq(&self, other: &Self) -> bool {
        self.input == other.input
            && self.answer == other.answer
            && self.display_answer == other.display_answer
    }
}
impl Eq for Entry {}

impl Entry {
    pub fn shown_answer(&self) -> std::borrow::Cow<'_, str> {
        if let Some(value) = &self.history_value {
            return std::borrow::Cow::Owned(value.display());
        }
        self.display_message.as_ref().map_or_else(
            || std::borrow::Cow::Borrowed(self.display_answer.as_deref().unwrap_or(&self.answer)),
            |message| {
                let mut text = crate::locale::render(message);
                if let Some(detail) = &self.display_detail {
                    text.push('\n');
                    text.push_str(detail);
                }
                std::borrow::Cow::Owned(text)
            },
        )
    }
}

/// A question standing in front of the window. Nothing behind it takes a
/// key or a press until it is answered; it is the shared question, drawn and
/// answered as every window's is.
pub enum Standing {
    /// The copy closing needed could not be written, so the window stayed.
    Unwritten(Question<Unwritten>),
    /// Work an earlier window kept that is not brought back, and why.
    Notice(Question<Noticed>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Noticed {
    /// Carry on; the copy stays where it is.
    Dismiss,
    LookAgain,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unwritten {
    KeepOpen,
    /// Write the copy again now, and close once it is written.
    TryAgain,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answered {
    Unwritten(Unwritten),
    Noticed(Noticed),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reply {
    Nothing,
    Changed,
    Answered(Answered),
}

impl Reply {
    fn of<A>(outcome: QuestionOutcome<A>, answered: impl FnOnce(A) -> Answered) -> Self {
        match outcome {
            QuestionOutcome::Nothing => Self::Nothing,
            QuestionOutcome::Changed => Self::Changed,
            QuestionOutcome::Answered(answer) => Self::Answered(answered(answer)),
        }
    }
}

macro_rules! with_question {
    ($standing:expr, $question:ident => $body:expr) => {
        match $standing {
            Standing::Unwritten($question) => $body,
            Standing::Notice($question) => $body,
        }
    };
}

impl Standing {
    pub fn unwritten(reason: &str) -> Self {
        Self::Unwritten(Question::new(
            crate::locale::text("Calculator could not keep your work"),
            crate::locale::message(
                "{reason}\nCalculator stays open, so nothing is lost. Closing it again tries again.",
                &[("reason", reason)],
            ),
            vec![
                Choice::new(
                    Unwritten::KeepOpen,
                    crate::locale::text("Keep open"),
                    Look::Plain,
                ),
                Choice::new(
                    Unwritten::TryAgain,
                    crate::locale::text("Try again"),
                    Look::Primary,
                ),
            ],
            0,
        ))
    }

    pub fn notice(reason: &str) -> Self {
        Self::Notice(Question::new(
            crate::locale::text("Calculator could not bring back work it kept earlier"),
            crate::locale::message(
                "{reason}\nThe copy is left where it is, for a Calculator that can read it.",
                &[("reason", reason)],
            ),
            vec![
                Choice::new(Noticed::Dismiss, crate::locale::text("OK"), Look::Plain),
                Choice::new(
                    Noticed::LookAgain,
                    crate::locale::text("Look again"),
                    Look::Primary,
                ),
            ],
            0,
        ))
    }

    fn lay_out(&mut self, window: Rect, text: &Text) {
        with_question!(self, question => {
            question.lay_out(window, text);
        });
    }

    pub fn paint(&self, canvas: &mut crate::canvas::Canvas, text: &Text) {
        with_question!(self, question => question.paint(canvas, text));
    }

    pub fn inspect(
        &self,
        hierarchy: &mut seeddesk_app_drawing::widget::Hierarchy,
        x: f64,
        y: f64,
    ) -> bool {
        with_question!(self, question => question.inspect(hierarchy, x, y))
    }

    pub fn areas(&self) -> Vec<Rect> {
        with_question!(self, question => question
            .placed()
            .map(|placed| placed.areas().collect())
            .unwrap_or_default())
    }

    pub fn commands(&self) -> seeddesk_app_widgets::commands::Table<usize> {
        with_question!(self, question => question.commands())
    }

    fn command(&mut self, index: usize) -> Reply {
        match self {
            Self::Unwritten(question) => Reply::of(question.command(index), Answered::Unwritten),
            Self::Notice(question) => Reply::of(question.command(index), Answered::Noticed),
        }
    }

    fn key(&mut self, key: ListKey, modifiers: TextFieldModifiers) -> Reply {
        match self {
            Self::Unwritten(question) => {
                Reply::of(question.key(key, modifiers), Answered::Unwritten)
            }
            Self::Notice(question) => Reply::of(question.key(key, modifiers), Answered::Noticed),
        }
    }

    fn release(&mut self) -> Reply {
        match self {
            Self::Unwritten(question) => Reply::of(question.release(), Answered::Unwritten),
            Self::Notice(question) => Reply::of(question.release(), Answered::Noticed),
        }
    }
}

/// The keys this window understands beyond the ones every text field does,
/// which the shared field input has already taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Enter,
    Escape,
    View(Command),
    History(ListKey),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// The answer on show, which a click puts on the clipboard.
    Answer,
    Key(usize),
    History(HistoryId),
    /// The button at the end of one line of the list, which puts the answer
    /// that line keeps on the clipboard rather than recalling its line.
    HistoryCopy(HistoryId),
    Play,
}

/// An append-only storage index, stable for the lifetime of this window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HistoryId(pub usize);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PlotRequest {
    key: plot::Painted,
    pointer: Option<(i32, i32)>,
    probe: Option<[u64; 2]>,
}

pub struct App {
    pub text: Text,
    /// The typed line and its answer: the calculator's display, set,
    /// measured and pressed in the theme's face for numerals
    /// ([`Text::numerals`]).
    pub numerals: Text,
    pub width: i32,
    pub height: i32,
    pub angle: Angle,
    pub line: Field,
    pub analysis: Arc<Analysis>,
    executor: Executor,
    pub pending: Option<u64>,
    pending_frames: Cell<u8>,
    deferred_enter: Option<u64>,
    fit_view: Option<(u64, ZoomPan)>,
    fitting: bool,
    view_revision: u64,
    next_definitions: Arc<Vec<Definition>>,
    pub programs: [Option<Arc<crate::shader::Program>>; 2],
    requested_plot: Cell<Option<PlotRequest>>,
    probe: Cell<Option<[u64; 2]>>,
    #[cfg(test)]
    auto_complete: Cell<bool>,
    /// A new number every time the line is sent to be worked out again: the
    /// request a reply must answer, and the line Enter and a fit wait for.
    pub serial: u64,
    /// Monotonic ID for each displayed analysis and its plot programs; prior results stay visible
    /// under their own ID while edits run. Painted, compiled, and noted state must key on this,
    /// never `App::serial`.
    pub analysis_revision: u64,
    /// A new number every time anything a copy of the session keeps
    /// changes: the line, the angle, the entered lines, their names or `ANS`.
    /// A close waits for the copy of exactly this revision.
    pub content_revision: u64,
    /// What the plot painted, kept while only the pointer moves.
    pub backdrop: Backdrop,
    /// The plot's view of the plane: where it looks and how closely. Until a
    /// person moves it, it follows what is drawn.
    pub view: ZoomPan,
    pub keypad_split: SplitPane,
    /// Line text the displayed answer came from, preventing re-solving on caret-only moves. Stored
    /// once as `Arc<str>` and shared by worker jobs and session snapshots.
    analysed: Arc<str>,
    /// What `ANS` stood for while that answer was worked out. Entering a line
    /// moves the answer on from under it, and that is what the next press of
    /// enter notices.
    analysed_answer: Option<f64>,
    analysed_answer_expr: Option<crate::expr::Expr>,
    analysed_answer_exact: bool,
    /// What the camera was last fitted for, so that a drawing of a different
    /// kind is always looked at afresh.
    drawn_for: Option<Drawing>,
    /// How much of a notch the wheel has turned over the line without
    /// coming to a whole one yet.
    scrubbing: f64,
    /// Every entered line, shared rather than copied by a copy of the
    /// session ([`crate::tape`]).
    pub history: Tape<Entry>,
    pub history_scroll: ScrollView,
    pub history_cursor: Option<HistoryId>,
    pub history_focus: bool,
    pub definitions: Arc<Vec<Definition>>,
    /// The last answer that was a number, which is the number `ANS` stands
    /// for. It is kept as the answer rather than as the twelve digits it was
    /// shown to, so a chain built on it is built on what was worked out.
    pub last_answer: Option<f64>,
    /// Optional simplified, angle-frozen closed-form expression behind `ANS`.
    pub(crate) last_answer_expr: Option<crate::expr::Expr>,
    /// Whether `last_answer` is exact when `last_answer_expr` is `None`.
    pub(crate) last_answer_exact: bool,
    pub pointer: Option<(i32, i32)>,
    pub buttons: ButtonInteraction<Target>,
    /// Where the second button went down on the plot, while it is held: the
    /// corner of the box the view is zoomed to when it is let go.
    pub boxing: Option<(i32, i32)>,
    /// Where a curve through space is looked at from, and whether it still
    /// follows what is drawn because nobody has turned or moved it.
    pub orbit: Orbit,
    pub orbit_follows: bool,
    /// How much of its time a flow on show is run for, which the time slider
    /// sets, and the slider's handle while the pointer holds it.
    pub along: f64,
    pub along_hold: Option<slider::Hold>,
    pub playing: Option<crate::time_slider::Playback>,
    /// The lines of a paste of several still to come, each put on the line
    /// and entered once the one before it was; the last is left on the line.
    pub queued: std::collections::VecDeque<String>,
    /// Whether the line just pasted is the first of several, to be entered
    /// as soon as it has been read.
    entering_paste: bool,
    pub standing: Option<Standing>,
    pub dirty: bool,
}

impl Drop for App {
    fn drop(&mut self) {
        // Retire large Arcs to the worker so final drop stays off the UI thread even if the worker
        // wakes before other fields drop.
        let old = std::mem::replace(&mut self.analysis, Arc::new(Analysis::of("", self.angle)));
        self.executor.retire_analysis(old);
        let old = std::mem::replace(&mut self.definitions, Arc::new(Vec::new()));
        self.executor.retire_definitions(old);
        let old = std::mem::replace(&mut self.next_definitions, Arc::new(Vec::new()));
        self.executor.retire_definitions(old);
        // The list of entered lines may be long, and this its last owner.
        seeddesk_app_storage::owned_work::retire(std::mem::take(&mut self.history));
    }
}

impl App {
    /// What is in view first: the answer line lists only the few solutions
    /// nearest zero, and the note about where it searched is about those.
    pub fn note_text(&self) -> Option<String> {
        (if self.pending.is_some() {
            self.backdrop.retained_note()
        } else {
            self.backdrop
                .found_note_at(self.analysis_revision, self.plot_view())
        })
        .or_else(|| self.analysis.note())
    }
    pub fn command_table(&self) -> seeddesk_app_widgets::commands::Table<u32> {
        let mut table = crate::commands::definitions();
        for command in &mut table.commands {
            if let Key::History(key) = command.action {
                command.enabled = !self.shows_plot()
                    && !self.history.is_empty()
                    && (key == ListKey::Tab || self.history_focus);
            }
        }
        table.map(crate::commands::id)
    }
    pub fn run_table_command(&mut self, action: u32) -> bool {
        if let Some(entry) = crate::commands::definitions()
            .commands
            .iter()
            .find(|c| crate::commands::id(c.action) == action)
        {
            self.key(entry.action);
            return true;
        }
        false
    }

    #[cfg(test)]
    pub fn new(text: Text) -> Self {
        Self::with_wake(text, None)
    }
    pub fn with_wake(
        text: Text,
        wake: Option<seeddesk_app_window::shell::calloop::ping::Ping>,
    ) -> Self {
        let angle = Angle::default();
        let numerals = text.numerals();
        Self {
            text,
            numerals,
            width: theme::INITIAL_WIDTH,
            height: theme::INITIAL_HEIGHT,
            angle,
            line: Field::new(),
            analysis: Arc::new(Analysis::of("", angle)),
            executor: Executor::new(wake),
            pending: None,
            pending_frames: Cell::new(0),
            deferred_enter: None,
            fit_view: None,
            fitting: false,
            view_revision: 0,
            next_definitions: Arc::new(Vec::new()),
            programs: [None, None],
            requested_plot: Cell::new(None),
            probe: Cell::new(None),
            #[cfg(test)]
            auto_complete: Cell::new(true),
            serial: 0,
            analysis_revision: 0,
            content_revision: 0,
            backdrop: Backdrop::background(),
            view: camera::starting(),
            orbit: Orbit::default(),
            orbit_follows: true,
            along: 1.0,
            along_hold: None,
            playing: None,
            queued: std::collections::VecDeque::new(),
            entering_paste: false,
            keypad_split: SplitPane::new(
                "keypad",
                Orientation::Stacked,
                Kept::Second,
                theme::keypad_sizes,
            ),
            analysed: Arc::from(""),
            analysed_answer: None,
            analysed_answer_expr: None,
            analysed_answer_exact: false,
            drawn_for: None,
            scrubbing: 0.0,
            history: Tape::new(),
            history_scroll: ScrollView::new(),
            history_cursor: None,
            history_focus: false,
            definitions: Arc::new(Vec::new()),
            last_answer: None,
            last_answer_expr: None,
            last_answer_exact: false,
            pointer: None,
            buttons: ButtonInteraction::new(),
            boxing: None,
            standing: None,
            dirty: true,
        }
    }

    pub fn set_scale(&self, scale: i32) {
        self.text.set_scale(scale);
        self.numerals.set_scale(scale);
    }

    pub fn resized(&mut self, width: i32, height: i32) {
        self.width = width.max(1);
        self.height = height.max(1);
        self.clamp_and_reveal_history();
        self.lay_out_standing();
        self.dirty = true;
    }

    pub fn layout(&self) -> Layout {
        layout::of(self.width, self.height, &self.keypad_split)
    }

    pub fn shows_plot(&self) -> bool {
        self.analysis.drawing().is_some()
    }

    pub fn state_of(&self, target: Target) -> ButtonState {
        let hovered = self.hovered();
        self.buttons.state(&target, hovered.as_ref(), true)
    }

    /// The ordinary button under the pointer, for the shared frontend cursor.
    pub fn hovered_button_state(&self) -> Option<ButtonState> {
        let target = self.hovered()?;
        match target {
            Target::Answer | Target::Key(_) | Target::HistoryCopy(_) | Target::Play => {
                Some(self.state_of(target))
            }
            Target::History(_) => None,
        }
    }

    pub fn key(&mut self, key: Key) {
        match key {
            Key::Enter => self.record(),
            Key::Escape => {
                self.line.clear();
                self.changed();
            }
            Key::View(command) => self.view_command(command),
            Key::History(key) => {
                self.history_key(key, false);
            }
        }
    }

    /// Ctrl+C copies the selection when present, or the answer when nothing is selected (so users
    /// can immediately copy out results).
    fn worth_copying(&self) -> String {
        if self.line.has_selection() {
            return self.line.selected_text().to_owned();
        }
        if self.pending.is_some() {
            return self.line.text().to_owned();
        }
        self.analysis
            .recordable()
            .unwrap_or_else(|| self.line.text().to_owned())
    }

    pub const KEY_ACTION: WidgetSource = widget_source!(Action);

    pub fn act(&mut self, action: Action) {
        match action {
            Action::Type(text) => {
                if self.line.insert(text) {
                    self.edited();
                }
            }
            Action::Wrap(before, after) => {
                if self.line.insert_pair(before, after) {
                    self.edited();
                }
            }
            Action::Rub => {
                if self.line.rub() {
                    self.edited();
                }
            }
            Action::Clear => {
                self.line.clear();
                self.changed();
            }
            Action::Enter => self.record(),
            Action::Angle => {
                self.angle = self.angle.toggled();
                self.changed();
            }
            // The key types the name rather than the digits, so what it put
            // down goes on meaning the answer before the line even after
            // another line has been entered.
            Action::Answer => {
                if self.line.insert(crate::expr::ANSWER_NAME) {
                    self.edited();
                }
            }
        }
    }

    /// Records the line and answer to history and selects the line for replacement. Re-evaluates
    /// first if `ANS` moved since analysis so holding Enter on `ANS\u{b2}` yields 4, 16, 256 rather
    /// than 4.
    pub fn record(&mut self) {
        if self.analysed_answer != self.last_answer
            || self.analysed_answer_expr != self.last_answer_expr
            || self.analysed_answer_exact != self.last_answer_exact
        {
            self.changed();
        }
        if let Some(revision) = self.pending {
            self.deferred_enter = Some(revision);
            return;
        }
        let Some(answer) = self.analysis.kept_answer() else {
            // A pasted line that cannot be entered stops the rest of the
            // paste, which may have needed it, where it can be seen.
            self.queued.clear();
            return;
        };
        if self.line.is_empty() {
            return;
        }
        self.content_revision = self.content_revision.wrapping_add(1);
        if let Some(value) = self.answer_number() {
            self.last_answer = Some(value);
            self.last_answer_expr = self.analysis.symbolic_answer.clone();
            self.last_answer_exact = self.analysis.answer_is_exact;
        }
        if self.analysis.definition.is_some() {
            let old = std::mem::replace(&mut self.definitions, Arc::clone(&self.next_definitions));
            self.executor.retire_definitions(old);
        }
        let display = self
            .analysis
            .history_display()
            .expect("a recordable answer");
        let display_answer = (display != answer).then_some(display);
        let offset = self.history_scroll.within(self.history_extent());
        self.history.push(Entry {
            input: self.line.text().to_owned(),
            display_answer,
            display_message: self.analysis.history_message(),
            display_detail: self.analysis.history_detail(),
            history_value: self.analysis.history_value(),
            answer,
        });
        let extent = self.history_extent();
        self.history_scroll.set(
            if offset == 0 {
                0
            } else {
                offset.saturating_add(1)
            },
            extent,
        );
        self.line.select_all();
        self.dirty = true;
        if let Some(next) = self.queued.pop_front() {
            if self.line.set_text(&next) {
                self.edited();
            }
            if !self.queued.is_empty() {
                self.record();
            }
        }
    }

    pub fn ask(&mut self, standing: Standing) {
        self.standing = Some(standing);
        self.lay_out_standing();
        // A press under way behind it is let go of: its release goes to the
        // question, never to what the press began on.
        let _ = self.buttons.cancel();
        self.history_scroll.release();
        self.view.drop_hold();
        self.boxing = None;
        // A press on a plot mark copies nothing, and marks that waited for
        // the pointer are shown: the question stands in front of the plot.
        self.backdrop.drop_press();
        self.backdrop.pointer_over_plot(false);
        self.dirty = true;
    }

    fn lay_out_standing(&mut self) {
        let window = Rect::new(0, 0, self.width, self.height);
        if let Some(standing) = &mut self.standing {
            standing.lay_out(window, &self.text);
        }
    }

    fn settle(&mut self, reply: Reply) -> Option<Answered> {
        match reply {
            Reply::Nothing => None,
            Reply::Changed => {
                self.dirty = true;
                None
            }
            Reply::Answered(answer) => {
                self.standing = None;
                self.dirty = true;
                Some(answer)
            }
        }
    }

    pub fn standing_pointer(&mut self, at: Option<(i32, i32)>) {
        if let Some(standing) = &mut self.standing {
            let moved = with_question!(standing, question => question.pointer_moved(at));
            self.dirty |= moved;
        }
    }

    pub fn standing_press(&mut self) {
        if let Some(standing) = &mut self.standing {
            let pressed = with_question!(standing, question => question.press());
            self.dirty |= pressed;
        }
    }

    pub fn standing_release(&mut self) -> Option<Answered> {
        let reply = self.standing.as_mut()?.release();
        self.settle(reply)
    }

    pub fn standing_key(
        &mut self,
        key: ListKey,
        modifiers: TextFieldModifiers,
    ) -> Option<Answered> {
        let reply = self.standing.as_mut()?.key(key, modifiers);
        self.settle(reply)
    }

    pub fn standing_command(&mut self, index: usize) -> Option<Answered> {
        let reply = self.standing.as_mut()?.command(index);
        self.settle(reply)
    }

    /// The whole session as it stands, for a copy to be made of off the
    /// window's thread. Nothing in it is copied here: the line, the names and
    /// the entered lines are shared ([`crate::tape`]).
    pub fn session(&self) -> crate::recovery::Session {
        debug_assert_eq!(&*self.analysed, self.line.text());
        let placed = self.plot_view();
        crate::recovery::Session {
            line: Arc::clone(&self.analysed),
            caret: self.line.caret(),
            angle: self.angle,
            last_answer: self.last_answer,
            last_answer_expr: self.last_answer_expr.clone(),
            definitions: Arc::clone(&self.definitions),
            tape: self.history.clone(),
            view: crate::recovery::Viewed {
                follows: self.view.follows(),
                scale: placed.scale(),
                at: placed.at(),
                drawn_for: self.drawn_for,
            },
        }
    }

    /// Snapshot identity compared on close: `content_revision` plus plot view. Close waits for this
    /// exact revision, so panning or zooming while writing keeps the window open just like typing.
    pub fn session_revision(&self) -> crate::recovery::Revision {
        let placed = self.plot_view();
        crate::recovery::Revision {
            content: self.content_revision,
            follows: self.view.follows(),
            camera: [
                placed.scale().0.to_bits(),
                placed.scale().1.to_bits(),
                placed.at().0.to_bits(),
                placed.at().1.to_bits(),
            ],
            drawn_for: self.drawn_for,
        }
    }

    /// Restores a saved session's line, entered history, definitions, and `ANS`. Only the line
    /// being typed is re-evaluated; kept entries and answers are reused without recomputing.
    pub fn adopt(&mut self, session: crate::recovery::Session) {
        self.history = session.tape;
        self.history_cursor = None;
        self.history_focus = false;
        let old = std::mem::replace(&mut self.definitions, Arc::clone(&session.definitions));
        self.executor.retire_definitions(old);
        let old = std::mem::replace(&mut self.next_definitions, session.definitions);
        self.executor.retire_definitions(old);
        self.last_answer = session.last_answer;
        self.last_answer_expr = session.last_answer_expr;
        self.last_answer_exact = self.last_answer_expr.is_some();
        self.angle = session.angle;
        // A view the person moved stays where they left it for the same kind
        // of drawing; one that followed what it drew follows the line again.
        if !session.view.follows {
            self.view = ZoomPan::new(camera::SETUP).showing(session.view.scale, session.view.at);
            self.drawn_for = session.view.drawn_for;
        }
        self.line.set_text(&session.line);
        self.line.place_caret(session.caret, false);
        self.clamp_and_reveal_history();
        self.changed();
    }

    fn answer_number(&self) -> Option<f64> {
        match &self.analysis.outcome {
            Outcome::Value(value) => Some(*value),
            Outcome::Solved { .. } => self.analysis.single_solution(),
            _ => None,
        }
    }

    pub const DRAG_ACTION: WidgetSource = widget_source!(Action);

    pub fn pointer_moved(&mut self, x: f64, y: f64) {
        let position = (whole_pixel(x), whole_pixel(y));
        let was_hovering = self.hovered();
        self.pointer = Some(position);
        // Newer marks of the same picture wait while the pointer rests on the
        // plot, so what is under it stays where it is.
        let on_plot = self.shows_plot()
            && self
                .layout()
                .stage
                .holds(f64::from(position.0), f64::from(position.1));
        if self.backdrop.pointer_over_plot(on_plot) {
            self.dirty = true;
        }
        if self.history_scroll.held() {
            let bar = self.history_bar();
            let extent = self.history_extent();
            self.dirty |= self.history_scroll.drag(bar, x, y, extent);
            return;
        }
        if let Some(hold) = self.along_hold {
            if let Some(slider) = self.time_slider() {
                self.set_along(hold.value(&slider, x));
            }
            return;
        }
        if self.orbit.held.is_some() {
            if self.orbit.drag(self.space_plot(), (x, y)) {
                self.orbit_follows = false;
                self.dirty = true;
            }
            return;
        }
        if self.boxing.is_some() {
            self.dirty = true;
            return;
        }
        if self.view.is_held() {
            // The plane follows the pointer, once it has travelled further
            // than a click would.
            let placed = self.plot_view();
            let moved = PointerEventKind::Motion { time: 0 };
            let at = (f64::from(position.0), f64::from(position.1));
            if self
                .view
                .pointer_at(&placed, at, &moved, TextFieldModifiers::default())
                .redraw
            {
                self.dirty = true;
            }
            return;
        }
        // The plot follows the pointer with a crosshair and a readout, so over
        // the plot every step of it is a new frame; anywhere else only a change
        // of what is under it is.
        let over_plot = self.shows_plot()
            && self
                .layout()
                .stage
                .holds(f64::from(position.0), f64::from(position.1));
        if over_plot || was_hovering != self.hovered() {
            self.dirty = true;
        }
    }

    pub fn pointer_left(&mut self) {
        let had = self.pointer.is_some();
        self.pointer = None;
        self.history_scroll.release();
        self.view.drop_hold();
        self.orbit.release();
        self.along_hold = None;
        let marks = self.backdrop.drop_press() | self.backdrop.pointer_over_plot(false);
        self.boxing = None;
        if self.buttons.cancel() || had || marks {
            self.dirty = true;
        }
    }

    /// Hit-tests the plot or hovered targets on press. Line presses never reach here because shared
    /// field input claims the whole box via `App::focus_text_field_at`.
    pub const PRESS_HIT_TEST: WidgetSource = widget_source!(HitTest);

    pub fn press(&mut self) {
        let Some((x, y)) = self.pointer else {
            return;
        };
        let layout = self.layout();
        let (at_x, at_y) = (f64::from(x), f64::from(y));
        if self.hovered() == Some(Target::Play) {
            self.buttons.press(Some(Target::Play));
            self.dirty = true;
            return;
        }
        if let Some(press) = self
            .time_slider()
            .and_then(|slider| slider.press(at_x, at_y))
        {
            self.playing = None;
            self.along_hold = Some(press.hold);
            if let Some(value) = press.value {
                self.set_along(value);
            }
            self.dirty = true;
            return;
        }
        if self.in_space() && layout.stage.holds(at_x, at_y) {
            let pivot = self.pivot_at((at_x, at_y));
            self.orbit.take((at_x, at_y), true, pivot);
            self.dirty = true;
            return;
        }
        if self.shows_plot() && layout.stage.holds(at_x, at_y) {
            // The plane follows the pointer once it has travelled further
            // than a click would; a press that never did is a click.
            let placed = self.plot_view();
            // What a click here would copy is decided now, before anything
            // newer arrives while the button is down.
            self.backdrop
                .press_mark(placed, (x, y), self.analysis_revision);
            self.view
                .start_pan(&placed, BTN_LEFT, (at_x, at_y), f64::from(CLICK_SLACK));
            // The press is the plot's, numbers on it included: the drag that
            // follows moves the plane rather than selecting their text.
            self.dirty = true;
            return;
        }
        if !self.shows_plot() {
            let extent = self.history_extent();
            let bar = self.history_bar();
            if self.history_scroll.press(bar, at_x, at_y, extent) {
                self.dirty = true;
                return;
            }
        }
        let hovered = self.hovered();
        if self.buttons.press(hovered) {
            self.dirty = true;
        }
    }

    pub const RELEASE_ACTION: WidgetSource = widget_source!(Action);

    pub fn release(&mut self) -> Option<Copy> {
        if self.history_scroll.release() {
            self.dirty = true;
            return None;
        }
        if self.along_hold.take().is_some() || self.orbit.release() {
            self.dirty = true;
            return None;
        }
        if self.view.is_held() {
            let pointer = self.pointer?;
            let placed = self.plot_view();
            let let_go = PointerEventKind::Release {
                time: 0,
                button: BTN_LEFT,
                serial: 0,
            };
            let pointed = self.view.pointer_at(
                &placed,
                (f64::from(pointer.0), f64::from(pointer.1)),
                &let_go,
                TextFieldModifiers::default(),
            );
            if pointed.taken {
                self.dirty = true;
                return self
                    .backdrop
                    .release_mark(
                        &self.analysis,
                        self.plot_view(),
                        pointer,
                        self.analysis_revision,
                        pointed.click == Some(BTN_LEFT),
                    )
                    .map(Copy::Text);
            }
        }
        if self.backdrop.drop_press() {
            self.dirty = true;
        }
        let hovered = self.hovered();
        let target = self.buttons.release(hovered.as_ref())?;
        self.dirty = true;
        match target {
            Target::Answer => self.answer_copy(),
            Target::Key(index) => {
                self.act(keypad::KEYS.get(index)?.action);
                None
            }
            Target::History(id) => {
                let entry = self.history.get(id.0)?.input.clone();
                self.history_focus = false;
                self.history_cursor = Some(id);
                if self.line.set_text(&entry) {
                    self.edited();
                }
                None
            }
            // The answer the line keeps, exactly as it was kept: never the
            // line worked out again under today's ANS.
            Target::HistoryCopy(id) => self.retained_answer(id),
            Target::Play => {
                self.toggle_play();
                None
            }
        }
    }

    pub const BOX_ACTION: WidgetSource = widget_source!(Action);

    pub fn press_box(&mut self) {
        let Some((x, y)) = self.pointer else {
            return;
        };
        let on_plot = self.layout().stage.holds(f64::from(x), f64::from(y));
        if self.in_space() && on_plot {
            // A curve through space has no plane to draw a box on; the
            // second button moves what the camera looks at instead.
            let at = (f64::from(x), f64::from(y));
            let pivot = self.pivot_at(at);
            self.orbit.take(at, false, pivot);
            self.dirty = true;
            return;
        }
        if self.shows_plot() && on_plot {
            self.boxing = Some((x, y));
            self.dirty = true;
        }
    }

    /// Release box zoom (ignoring click-sized boxes via `zoom::chosen`): curves stretch
    /// independently along each axis, whereas plane drawings stay square around the box.
    pub fn release_box(&mut self) {
        if self.orbit.release() {
            self.dirty = true;
            return;
        }
        let Some(from) = self.boxing.take() else {
            return;
        };
        self.dirty = true;
        let Some(to) = self.pointer else {
            return;
        };
        let stage = self.layout().stage;
        let Some(chosen) = zoom::chosen(from, to, stage) else {
            return;
        };
        let placed = self.plot_view();
        let (left, top) = placed.to_content((f64::from(chosen.x), f64::from(chosen.y)));
        let (right, bottom) =
            placed.to_content((f64::from(chosen.right()), f64::from(chosen.bottom())));
        let of_the_plane = matches!(
            self.analysis.drawing(),
            Some(
                Drawing::Field
                    | Drawing::Contour
                    | Drawing::Path
                    | Drawing::Domain
                    | Drawing::Escape
                    | Drawing::Vectors
                    | Drawing::Cloud
            )
        );
        let shown = if of_the_plane {
            Shown::square_around((left, right), (bottom, top))
        } else {
            Shown::spanning((left, right), (bottom, top))
        };
        self.view.fit(&placed, shown.whole, shown.fit);
    }

    /// Wheel or two-finger scroll: scrubs a number under the pointer in the line; over the plot,
    /// zooms around the pointer (Ctrl stretches horizontal axis, Shift vertical) and pans on tilt
    /// or two-finger drag.
    pub fn wheel(&mut self, turn: &PointerEventKind, modifiers: TextFieldModifiers) {
        let PointerEventKind::Axis {
            horizontal,
            vertical,
            ..
        } = turn
        else {
            return;
        };
        let Some((x, y)) = self.pointer else {
            return;
        };
        // A wheel counts in notches and a touchpad in pixels; a number is
        // scrubbed by however much either of them said.
        let amount = if vertical.discrete == 0 {
            vertical.absolute / 40.0
        } else {
            f64::from(vertical.discrete)
        };
        if self.scrub(x, y, amount) {
            return;
        }
        if !self.shows_plot() && self.layout().stage.holds(f64::from(x), f64::from(y)) {
            let extent = self.history_extent();
            self.dirty |= self.history_scroll.wheel(
                Wheel::of(vertical),
                3,
                f64::from(theme::history_row_height()),
                extent,
            );
            return;
        }
        let placed = self.plot_view();
        let at = (f64::from(x), f64::from(y));
        if !self.shows_plot() || !placed.area.holds(at.0, at.1) {
            return;
        }
        if self.in_space() {
            let pivot = self.pivot_at(at);
            self.orbit.zoom_about(pivot, -amount);
            self.orbit_follows = false;
            self.dirty = true;
            return;
        }
        if self
            .view
            .wheel(&placed, at, horizontal, vertical, modifiers)
        {
            self.dirty = true;
        }
    }

    pub fn plot_pointer(&mut self, kind: &PointerEventKind, modifiers: TextFieldModifiers) -> bool {
        let Some((x, y)) = self.pointer else {
            return false;
        };
        if !self.shows_plot() && !self.view.is_held() {
            return false;
        }
        if self.in_space() {
            return match kind {
                PointerEventKind::Press { button, .. } if *button == BTN_MIDDLE => {
                    let at = (f64::from(x), f64::from(y));
                    let pivot = self.pivot_at(at);
                    self.orbit.take(at, false, pivot);
                    self.dirty = true;
                    true
                }
                PointerEventKind::Release { .. } => {
                    self.dirty |= self.orbit.release();
                    true
                }
                _ => false,
            };
        }
        let placed = self.plot_view();
        let pointed = self
            .view
            .pointer_at(&placed, (f64::from(x), f64::from(y)), kind, modifiers);
        if pointed.redraw {
            self.dirty = true;
        }
        pointed.taken
    }

    pub fn pinch(&mut self, pinch: &Pinch) {
        if !self.shows_plot() {
            return;
        }
        let placed = self.plot_view();
        if self.view.pinch(&placed, pinch) {
            self.dirty = true;
        }
    }

    pub fn plot_view(&self) -> Placed {
        self.view.place(self.layout().stage, None)
    }

    pub fn in_space(&self) -> bool {
        matches!(
            self.analysis.drawing(),
            Some(Drawing::Space | Drawing::Solid)
        )
    }

    pub fn space_plot(&self) -> Rect {
        plot::chart(&self.plot_view()).plot
    }

    pub fn time_slider(&self) -> Option<slider::Slider> {
        self.analysis.time_span()?;
        crate::time_slider::slider(self.space_plot(), self.along)
    }

    /// Play the flow on show from where its slider stands — from its start,
    /// when it stands at the end — or stop it playing.
    pub fn toggle_play(&mut self) {
        self.dirty = true;
        if self.playing.take().is_some() || self.analysis.time_span().is_none() {
            return;
        }
        if self.along >= 1.0 {
            self.set_along(0.0);
        }
        self.playing = Some(crate::time_slider::Playback::default());
    }

    pub fn play(&mut self, now: std::time::Instant, settled: bool) -> bool {
        let Some(mut playback) = self.playing else {
            return false;
        };
        if self.analysis.time_span().is_none() {
            self.playing = None;
            return true;
        }
        // A curve through space is a view of what is already worked out, so
        // every frame of it is finished.
        let settled = settled || self.in_space();
        let along = playback.advance(self.along, now, settled);
        self.playing = (along < 1.0).then_some(playback);
        let moved = along != self.along;
        self.set_along(along);
        moved || self.playing.is_none()
    }

    fn set_along(&mut self, along: f64) {
        let along = along.clamp(0.0, 1.0);
        if along != self.along {
            self.along = along;
            self.dirty = true;
        }
    }

    /// What the camera answers to with the pointer at `at`: the nearest
    /// part of the curve drawn under it, or where the point looked at would
    /// be under it when no part of the curve is near.
    fn pivot_at(&self, at: (f64, f64)) -> [f64; 3] {
        let plot = self.space_plot();
        let reach = self.analysis.time_span().map_or(f64::INFINITY, |span| {
            crate::time_slider::time(span, self.along)
        });
        let picked = match &self.analysis.space {
            Some(spatial) => crate::space::under(spatial, &self.orbit, plot, at, reach),
            None => crate::solid::hit(&self.analysis, &self.orbit, plot, at),
        };
        picked.unwrap_or_else(|| self.orbit.under(plot, at, self.orbit.distance))
    }

    fn fit_space(&mut self) {
        if let Some((low, high)) = self.analysis.space_box() {
            self.orbit = Orbit::fitted(low, high).filling((low, high), self.space_plot());
            self.orbit_follows = true;
            self.dirty = true;
        }
    }

    /// Zoom keys step in/out about the pointer when over the plot (else center); `ActualSize` and
    /// `Fit` both fit the whole drawing because a plot has no intrinsic screen size.
    fn view_command(&mut self, command: Command) {
        if self.in_space() {
            match command {
                Command::ActualSize | Command::Fit => self.fit_space(),
                Command::ZoomIn => {
                    self.orbit.zoom(2.0);
                    self.orbit_follows = false;
                }
                Command::ZoomOut => {
                    self.orbit.zoom(-2.0);
                    self.orbit_follows = false;
                }
            }
            self.dirty = true;
            return;
        }
        match command {
            Command::ActualSize | Command::Fit => self.fit(),
            Command::ZoomIn | Command::ZoomOut => {
                if !self.shows_plot() {
                    return;
                }
                let placed = self.plot_view();
                let stage = placed.area;
                let middle = (
                    f64::from(stage.x) + f64::from(stage.width) / 2.0,
                    f64::from(stage.y) + f64::from(stage.height) / 2.0,
                );
                let anchor = self
                    .pointer
                    .map(|(x, y)| (f64::from(x), f64::from(y)))
                    .filter(|&(x, y)| stage.holds(x, y))
                    .unwrap_or(middle);
                if self.view.carry_out(&placed, command, anchor, None) {
                    self.dirty = true;
                }
            }
        }
    }

    pub const HIT_TEST: WidgetSource = widget_source!(HitTest);

    pub fn hovered(&self) -> Option<Target> {
        let (x, y) = self.pointer?;
        self.target_at(f64::from(x), f64::from(y))
    }

    pub fn target_at(&self, at_x: f64, at_y: f64) -> Option<Target> {
        let layout = self.layout();
        if self.answer_can_be_copied() && layout.answer.holds(at_x, at_y) {
            return Some(Target::Answer);
        }
        if let Some(index) = keypad::at(layout.keypad, at_x, at_y) {
            return Some(Target::Key(index));
        }
        if self.analysis.time_span().is_some()
            && crate::time_slider::button(self.space_plot())
                .is_some_and(|button| button.holds(at_x, at_y))
        {
            return Some(Target::Play);
        }
        if !self.shows_plot() {
            if let Some((id, area)) = self
                .visible_history()
                .find(|(_, area)| area.holds(at_x, at_y))
            {
                if layout::history_copy(area).holds(at_x, at_y) {
                    return Some(Target::HistoryCopy(id));
                }
                return Some(Target::History(id));
            }
        }

        None
    }

    pub fn history_extent(&self) -> Extent {
        Extent::new(
            self.history.len(),
            usize::try_from(self.layout().stage.height / theme::history_row_height())
                .unwrap_or(0)
                .max(1),
        )
    }
    pub fn history_bar(&self) -> seeddesk_app_widgets::scrollbar::Scrollbar {
        self.history_scroll.bar(
            layout::history_track(self.layout().stage),
            self.history_extent(),
        )
    }
    pub fn visible_history(&self) -> impl Iterator<Item = (HistoryId, crate::geom::Rect)> + '_ {
        let stage = self.layout().stage;
        let offset = self.history_scroll.within(self.history_extent());
        (0..layout::history_rows(stage)).filter_map(move |row| {
            self.history
                .len()
                .checked_sub(offset.saturating_add(row).saturating_add(1))
                .map(|index| (HistoryId(index), layout::history_row(stage, row)))
        })
    }
    pub fn clamp_and_reveal_history(&mut self) {
        self.history_scroll.clamp(self.history_extent());
        if self.history_focus {
            self.reveal_history_cursor();
        }
    }
    pub fn divider_key(&mut self, key: ListKey, control: bool) -> bool {
        let layout = self.layout();
        let taken = seeddesk_app_widgets::split_pane::key_in_window(
            &mut [(&mut self.keypad_split, &layout.split)],
            key,
            control,
        );
        if taken {
            self.clamp_and_reveal_history();
        }
        taken
    }
    pub fn divider_pointer(
        &mut self,
        event: &seeddesk_app_window::shell::PointerEvent,
    ) -> seeddesk_app_widgets::split_pane::Pointed {
        let pointed = self.keypad_split.pointer(&self.layout().split, event);
        if pointed.redraw {
            self.clamp_and_reveal_history();
        }
        pointed
    }
    pub fn appearance_changed(&mut self) {
        self.backdrop.clear();
        self.requested_plot.set(None);
        self.clamp_and_reveal_history();
        self.lay_out_standing();
        self.dirty = true;
    }
    fn reveal_history_cursor(&mut self) {
        if let Some(id) = self.history_cursor {
            if let Some(row) = self.history.len().checked_sub(id.0.saturating_add(1)) {
                let extent = self.history_extent();
                self.history_scroll.reveal(row, 1, extent);
            }
        }
    }
    /// Exact retained clipboard bytes, independent of the current ANS,
    /// definitions, region, input selection or pending calculation.
    pub fn retained_answer(&self, id: HistoryId) -> Option<Copy> {
        self.history
            .get(id.0)
            .map(|entry| match &entry.history_value {
                Some(crate::analysis::HistoryValue::List(values)) => Copy::List(values.clone()),
                _ => Copy::Text(entry.answer.clone()),
            })
    }

    pub fn answer_copy(&self) -> Option<Copy> {
        match self.analysis.listed() {
            Some(values) => Some(Copy::List(values.clone())),
            None => self.analysis.recordable().map(Copy::Text),
        }
    }

    pub fn listed_answer_copy(&self) -> Option<Copy> {
        if self.line.has_selection() || self.pending.is_some() {
            return None;
        }
        self.analysis
            .listed()
            .map(|values| Copy::List(values.clone()))
    }

    /// Ctrl+C in keyboard-focused history extracts its stored answer; Enter
    /// continues to recall the expression for a fresh calculation.
    pub fn selected_history_answer(&self) -> Option<Copy> {
        self.history_focus
            .then_some(self.history_cursor)
            .flatten()
            .and_then(|id| self.retained_answer(id))
    }

    pub fn history_key(&mut self, key: ListKey, shift: bool) -> bool {
        if self.shows_plot() || self.history.is_empty() {
            self.history_focus = false;
            return false;
        }
        if key == ListKey::Tab {
            self.history_focus = !self.history_focus && !shift;
            if self.history_focus {
                let visible = self
                    .visible_history()
                    .any(|(id, _)| Some(id) == self.history_cursor);
                if !visible {
                    let cursor = self.visible_history().next().map(|(id, _)| id);
                    self.history_cursor = cursor;
                }
            }
            self.dirty = true;
            return true;
        }
        if !self.history_focus {
            return false;
        }
        if key == ListKey::Escape {
            self.history_focus = false;
            self.dirty = true;
            return true;
        }
        if key == ListKey::Enter {
            if let Some(id) = self.history_cursor {
                let input = self.history[id.0].input.clone();
                self.history_focus = false;
                if self.line.set_text(&input) {
                    self.edited();
                }
            }
            self.dirty = true;
            return true;
        }
        let cursor = self
            .history_cursor
            .and_then(|id| self.history.len().checked_sub(id.0 + 1));
        let extent = self.history_extent();
        if let Some(row) = seeddesk_app_widgets::table::moved_index(
            key,
            cursor,
            self.history.len(),
            1,
            extent.viewport,
        ) {
            self.history_cursor = Some(HistoryId(self.history.len() - 1 - row));
            self.reveal_history_cursor();
            self.dirty = true;
            return true;
        }
        false
    }

    /// True when the answer is a copyable result rather than a failure or empty-line explanation,
    /// matching `Analysis::recordable`.
    pub fn answer_can_be_copied(&self) -> bool {
        self.pending.is_none()
            && !matches!(
                &self.analysis.outcome,
                Outcome::Nothing | Outcome::Trouble { .. }
            )
    }

    /// Scrub a digit under `(x, y)` by its place value without refitting the plot view,
    /// accumulating fractional touchpad deltas into whole notches; returns true whenever over the
    /// line so the event is consumed.
    fn scrub(&mut self, x: i32, y: i32, amount: f64) -> bool {
        let text = self.line.text();
        let Some((index, caret)) = self.text_field().and_then(|view| {
            if !view.area.holds(f64::from(x), f64::from(y)) {
                return None;
            }
            // The nearest place between two characters is half a character
            // either side of the one under the pointer, which is the one on
            // whichever side of that place the pointer stands.
            let nearest = view.try_caret_at(f64::from(x))?.byte;
            let caret_x = view.try_span(nearest, nearest)?.0;
            let under = if x < caret_x {
                text[..nearest]
                    .char_indices()
                    .next_back()
                    .map_or(nearest, |(index, _)| index)
            } else {
                nearest
            };
            Some((under, self.line.caret()))
        }) else {
            self.scrubbing = 0.0;
            return false;
        };
        // Up, which wheels count as negative, counts up.
        self.scrubbing -= amount;
        let notches = self.scrubbing.trunc();
        if notches == 0.0 {
            return true;
        }
        self.scrubbing -= notches;
        #[allow(clippy::cast_possible_truncation)]
        let notches = notches.clamp(-1000.0, 1000.0) as i64;
        let Some((line, caret)) = scrub::scrubbed(self.line.text(), index, notches, caret) else {
            return true;
        };
        if self.line.set_text(&line) {
            self.line.place_caret(caret, false);
            let placed = self.plot_view();
            self.view.stop_following(&placed);
            self.edited();
        }
        true
    }

    /// The line may have changed. Work it out again only if it really did:
    /// moving the caret along an equation is not a reason to solve it again.
    fn edited(&mut self) {
        if self.line.text() == &*self.analysed {
            self.dirty = true;
            return;
        }
        self.changed();
    }

    /// Re-analyse the line and refit the plot until the user pans/zooms, only reclaiming the view
    /// if the drawing kind changes (e.g. stretched curve to circle); non-drawing edits like `x^2+`
    /// leave the plot untouched.
    fn changed(&mut self) {
        self.content_revision = self.content_revision.wrapping_add(1);
        self.analysed = Arc::from(self.line.text());
        self.analysed_answer = self.last_answer;
        self.analysed_answer_expr = self.last_answer_expr.clone();
        self.analysed_answer_exact = self.last_answer_exact;
        self.serial = self.serial.wrapping_add(1);
        self.deferred_enter = None;
        // A press on a plot mark is for the line as it was: it copies nothing.
        self.backdrop.forget_press();
        if self.pending.is_none() {
            self.pending_frames.set(0);
        }
        self.executor.invalidate();
        self.requested_plot.set(None);
        self.probe.set(None);
        self.history_focus = false;
        self.fitting = false;
        if self.line.is_empty() {
            self.pending = None;
            self.install(Arc::new(Analysis::of("", self.angle)), [None, None]);
            self.fit_view = None;
        } else {
            self.pending = Some(self.serial);
            self.view_revision = self.view_revision.wrapping_add(1);
            self.fit_view = Some((self.view_revision, self.view.clone()));
            self.executor.submit(
                Job::Analyse {
                    revision: self.serial,
                    view_revision: self.view_revision,
                    input: Arc::clone(&self.analysed),
                    answer: self.last_answer.map(|value| {
                        crate::expr::Answer::symbolic(
                            value,
                            self.last_answer_expr.clone(),
                            self.last_answer_exact,
                        )
                    }),
                    angle: self.angle,
                    definitions: Arc::clone(&self.definitions),
                },
                true,
            );
        }
        self.dirty = true;
        #[cfg(test)]
        if self.auto_complete.get() {
            self.complete_work();
        }
    }

    /// Keep transient replies from changing the answer for one painted frame.
    /// A still-pending reply asks for one follow-up frame, not a polling loop.
    pub fn begin_feedback_frame(&self) -> bool {
        if self.pending.is_none() {
            self.pending_frames.set(0);
            return false;
        }
        let frames = self.pending_frames.get();
        self.pending_frames.set(frames.saturating_add(1).min(2));
        frames == 0
    }

    pub fn answer_text(&self) -> String {
        let previous = self.analysis.answer();
        if self.pending.is_some() && self.pending_frames.get() >= 2 {
            if previous.is_empty() {
                crate::locale::text("Calculating…").to_owned()
            } else if previous.len() > 4096 {
                format!(
                    "{}\n{previous}",
                    crate::locale::text("Updating the previous answer.")
                )
            } else {
                crate::locale::message(
                    "{previous}  (updating…)",
                    &[("previous", &(previous).to_string())],
                )
            }
        } else {
            previous
        }
    }
    fn fail(&mut self, message: crate::locale::Error) {
        self.pending = None;
        self.deferred_enter = None;
        self.fitting = false;
        let mut analysis = Analysis::of("", self.angle);
        analysis.outcome = Outcome::Trouble {
            message,
            start: 0,
            end: self.line.text().len(),
        };
        self.install(Arc::new(analysis), [None, None]);
        self.dirty = true;
    }
    /// Put `analysis` on show with the programs that draw it, as one new
    /// [`App::analysis_revision`]: nothing painted or compiled for the one
    /// before can pass for it.
    fn install(
        &mut self,
        analysis: Arc<Analysis>,
        programs: [Option<Arc<crate::shader::Program>>; 2],
    ) {
        let old = std::mem::replace(&mut self.analysis, analysis);
        self.executor.retire_analysis(old);
        self.programs = programs;
        self.analysis_revision = self.analysis_revision.wrapping_add(1);
    }
    fn apply_fit(&mut self, view_revision: u64, fit: Option<Shown>) {
        let valid = self
            .fit_view
            .as_ref()
            .is_some_and(|(revision, view)| *revision == view_revision && *view == self.view);
        if self
            .fit_view
            .as_ref()
            .is_some_and(|(revision, _)| *revision == view_revision)
        {
            self.fit_view = None;
        }
        if !valid {
            return;
        }
        let placed = self.plot_view();
        match fit {
            Some(shown) => {
                self.view.fit(&placed, shown.whole, shown.fit.following());
            }
            None => self.view = camera::starting().fitted(Fit::new()),
        }
        self.drawn_for = self.analysis.drawing();
        self.fit_view = None;
    }
    pub fn receive_work(&mut self) {
        self.request_plot(self.text.scale());
        match self.executor.take() {
            Some(WorkResult::Analysis {
                revision,
                view_revision,
                analysis,
                fit,
                definitions,
                programs,
            }) if self.pending == Some(revision) && revision == self.serial => {
                self.pending = None;
                self.install(analysis, programs);
                let old = std::mem::replace(&mut self.next_definitions, definitions);
                self.executor.retire_definitions(old);
                if let Some(drawing) = self.analysis.drawing() {
                    self.history_focus = false;
                    let fresh = Some(drawing) != self.drawn_for;
                    if matches!(drawing, Drawing::Space | Drawing::Solid)
                        && (self.orbit_follows || fresh)
                    {
                        self.fit_space();
                    }
                    if self.view.follows() || fresh {
                        self.apply_fit(view_revision, fit);
                    }
                }
                self.dirty = true;
                if self.deferred_enter.take() == Some(revision) {
                    self.record();
                }
            }
            Some(WorkResult::Fit {
                revision,
                view_revision,
                fit,
            }) if revision == self.serial => {
                self.fitting = false;
                self.apply_fit(view_revision, fit);
                self.dirty = true;
                self.requested_plot.set(None);
            }
            Some(WorkResult::Plot(scene)) => {
                let refining = scene.refining;
                if self.backdrop.accept(scene) {
                    self.dirty = true;
                    if refining {
                        self.requested_plot.set(None);
                    }
                }
            }
            Some(WorkResult::Failed(reason)) => self.fail(reason),
            _ => {}
        }
    }
    #[cfg(test)]
    pub fn requested_plot_for_test(&self) {
        self.requested_plot.set(None);
    }
    pub fn request_probe(&self, x: f64, y: f64) {
        self.probe.set(Some([x.to_bits(), y.to_bits()]));
        self.request_plot(self.text.scale());
    }
    pub fn request_plot(&self, scale: i32) {
        self.backdrop
            .require_magnitude(self.analysis.drawing() == Some(Drawing::Field));
        // A curve through space was worked out whole with its line, and is
        // only looked at from somewhere else: nothing is left to work out.
        if !self.shows_plot() || self.fitting || self.pending.is_some() || self.in_space() {
            return;
        }
        let placed = self.plot_view();
        let key = plot::identity(
            placed,
            self.analysis_revision,
            scale,
            self.backdrop.requested_on_card(),
        )
        .running(self.along);
        let pointer = self
            .pointer
            .filter(|(x, y)| placed.area.holds_pixel(*x, *y));
        let requested = PlotRequest {
            key,
            pointer,
            probe: self.probe.get(),
        };
        let old = self.requested_plot.replace(Some(requested));
        self.backdrop.want(key);
        if old != Some(requested) {
            self.executor.submit(
                Job::Plot {
                    analysis: Arc::clone(&self.analysis),
                    placed,
                    serial: self.analysis_revision,
                    scale,
                    on_card: self.backdrop.requested_on_card(),
                    pointer,
                    probe: self.probe.get(),
                    along: self.along,
                },
                old.is_some_and(|old| old.key != key),
            );
        }
        #[cfg(test)]
        if self.auto_complete.get() {
            while self.executor.complete() {
                if let Some(WorkResult::Plot(scene)) = self.executor.take() {
                    let refining = scene.refining;
                    self.backdrop.accept(scene);
                    if refining {
                        self.executor.submit(
                            Job::Plot {
                                analysis: Arc::clone(&self.analysis),
                                placed,
                                serial: self.analysis_revision,
                                scale,
                                on_card: self.backdrop.requested_on_card(),
                                pointer,
                                probe: self.probe.get(),
                                along: self.along,
                            },
                            false,
                        );
                    }
                }
            }
        }
    }
    #[cfg(test)]
    pub fn hold_work(&self) {
        self.auto_complete.set(false);
    }
    #[cfg(test)]
    pub fn resume_work(&mut self) {
        self.auto_complete.set(true);
        self.complete_work();
    }
    #[cfg(test)]
    pub fn complete_work(&mut self) {
        while self.executor.complete() {
            self.receive_work();
        }
    }
    pub fn fit(&mut self) {
        if self.pending.is_some() {
            return;
        }
        self.fitting = true;
        self.view_revision = self.view_revision.wrapping_add(1);
        self.fit_view = Some((self.view_revision, self.view.clone()));
        self.executor.submit(
            Job::Fit {
                revision: self.serial,
                view_revision: self.view_revision,
                analysis: Arc::clone(&self.analysis),
            },
            true,
        );
        self.requested_plot.set(None);
        self.backdrop.clear();
        #[cfg(test)]
        if self.auto_complete.get() {
            self.complete_work();
        }
    }
}

pub const TYPING_HIT_TEST: WidgetSource = widget_source!(HitTest);
pub const TYPING_ACTION: WidgetSource = widget_source!(Action);

impl Host for App {
    fn text_field(&self) -> Option<field_input::View<'_>> {
        if self.history_focus {
            return None;
        }
        Some(seeddesk_app_widgets::text_field_view!(
            &self.line.inner,
            &self.numerals,
            controls::field_text_area(self.layout().field),
            theme::typing_text_size()
        ))
    }
    fn text_field_mut(&mut self) -> Option<&mut seeddesk_app_widgets::field::Field> {
        if self.history_focus {
            None
        } else {
            Some(&mut self.line.inner)
        }
    }
    /// The whole box is the line's, its margin included, so a press beside
    /// the first character puts the caret before it.
    fn focus_text_field_at(&mut self, x: f64, y: f64) -> bool {
        let focused = self.layout().field.holds(x, y);
        if focused {
            self.history_focus = false;
        }
        focused
    }
    fn text_field_changed(&mut self) {
        self.edited();
        if std::mem::take(&mut self.entering_paste) {
            self.record();
        } else {
            // Typing over a paste being entered takes over from it.
            self.queued.clear();
        }
    }
    fn copy_field_text(&self) -> Option<String> {
        Some(self.worth_copying())
    }
    /// Cutting takes what it copies away with it, so with nothing selected it
    /// is the line rather than the answer: an answer cannot be cut out of
    /// anything.
    fn select_cut(&mut self) {
        if !self.line.has_selection() {
            self.line.select_all();
        }
    }
    fn insert_field_text(&mut self, text: &str) -> bool {
        self.line.insert(text)
    }
    /// Multi-line paste submits each non-blank line in order like Enter (e.g. definitions before a
    /// plot) and leaves the last non-blank line in the input field.
    fn paste_field_text(&mut self, text: &str) -> bool {
        let lines: Vec<&str> = text
            .lines()
            .filter(|line| !line.trim().is_empty())
            .collect();
        let Some((first, rest)) = lines.split_first() else {
            return false;
        };
        self.queued = rest.iter().map(|line| (*line).to_owned()).collect();
        let changed = self.insert_field_text(first);
        if !self.queued.is_empty() {
            if changed {
                self.entering_paste = true;
            } else {
                self.record();
            }
        }
        changed
    }
}

#[cfg(test)]
pub fn type_in(app: &mut App, input: &str) {
    let mut keys = field_input::Input::new(field_input::Clipboard::default());
    // Keys reach a window only once the keyboard has entered it, which is
    // what gives the line its window focus and so its caret.
    keys.focus(app, true);
    for character in input.chars() {
        let typed = character.to_string();
        keys.key(
            app,
            seeddesk_app_widgets::keys::Key::Character.keysym(Some(&typed)),
            Some(&typed),
            TextFieldModifiers::default(),
        );
    }
    app.request_plot(app.text.scale());
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::{type_in, App, Entry, HistoryId, Host, Key, ListKey as K, Target, WorkResult};
    use crate::analysis::{Drawing, Outcome};
    use crate::eval::Angle;
    use crate::expr::Var;
    use crate::keypad::{self, Action};
    use crate::test_support::{
        app, centre, click_at, click_centre, enter, key_index, move_to_centre, plot_view,
        record_numbers, replace_type, typing, with_all_regions, RestoreAppearance, Surface,
    };
    use crate::theme;
    use seeddesk_app_widgets::field_input::{Clipboard, Input};
    use seeddesk_app_widgets::zoom_pan::{AxisScroll, Command};
    use seeddesk_app_window::shell::PointerEventKind;
    use seeddesk_ui::TextFieldModifiers;

    fn paste(app: &mut App, text: &str) {
        if app.paste_field_text(text) {
            app.text_field_changed();
        }
    }

    fn replace_paste(app: &mut App, text: &str) {
        app.line.select_all();
        paste(app, text);
    }

    fn held(input: &str) -> App {
        let mut app = app();
        app.auto_complete.set(false);
        paste(&mut app, input);
        app
    }

    fn finish_job(app: &App) -> WorkResult {
        let ticket = app.executor.take_job().unwrap();
        app.executor.finish(ticket).unwrap()
    }

    fn deliver(app: &mut App, result: WorkResult) {
        app.executor.deliver(result);
        app.receive_work();
    }

    /// The part of the plane the plot shows: left, right, bottom, top.
    fn seen(app: &App) -> (f64, f64, f64, f64) {
        let seen = app.plot_view().visible();
        (seen.x, seen.right(), seen.y, seen.bottom())
    }

    fn scroll(app: &mut App, notches: f64, modifiers: TextFieldModifiers) {
        let vertical = if notches.fract() == 0.0 {
            AxisScroll {
                discrete: notches as i32,
                ..AxisScroll::default()
            }
        } else {
            AxisScroll {
                absolute: notches * 40.0,
                ..AxisScroll::default()
            }
        };
        app.wheel(
            &PointerEventKind::Axis {
                time: 0,
                horizontal: AxisScroll::default(),
                vertical,
                source: None,
            },
            modifiers,
        );
    }

    fn scroll_plain(app: &mut App, notches: f64) {
        scroll(app, notches, TextFieldModifiers::default());
    }

    fn nudge_pointer(app: &mut App, dx: i32, dy: i32) {
        let (x, y) = app.pointer.unwrap();
        app.pointer_moved(f64::from(x + dx), f64::from(y + dy));
    }

    fn drag_box(app: &mut App, from: (i32, i32), to: (i32, i32)) {
        app.pointer_moved(f64::from(from.0), f64::from(from.1));
        app.press_box();
        app.pointer_moved(f64::from(to.0), f64::from(to.1));
        app.release_box();
    }

    fn control() -> TextFieldModifiers {
        TextFieldModifiers {
            control: true,
            ..TextFieldModifiers::default()
        }
    }

    fn press_key(app: &mut App, action: Action) {
        let area = keypad::area_of(app.layout().keypad, key_index(action));
        click_centre(app, area);
    }

    #[test]
    fn queries_history_copy_extracts_the_retained_answer_and_enter_recalls_expression() {
        let mut app = typing("10");
        app.record();
        paste(&mut app, "ANS*2");
        app.record();
        assert_eq!(app.history[1].answer, "2e1");
        paste(&mut app, "7");
        app.record();
        assert_eq!(app.last_answer, Some(7.0));
        app.history_key(K::Tab, false);
        app.history_key(K::Down, false);
        assert_eq!(app.history_cursor, Some(HistoryId(1)));
        assert_eq!(
            app.selected_history_answer(),
            Some(super::Copy::Text("2e1".to_owned()))
        );
        app.history_key(K::Enter, false);
        assert_eq!(app.line.text(), "ANS*2");
        assert_eq!(app.analysis.outcome, Outcome::Value(14.0));
        assert!(app.selected_history_answer().is_none());
        assert_eq!(
            app.retained_answer(HistoryId(1)),
            Some(super::Copy::Text("2e1".to_owned()))
        );
        assert!(app.retained_answer(HistoryId(99)).is_none());
    }

    #[test]
    fn queries_replace_pending_answers_and_keep_enter_bound_to_the_latest_request() {
        let mut app = held("convert: 12 in to cm");
        let old_reply = finish_job(&app);
        app.key(Key::Enter);
        replace_paste(&mut app, "days: 2028-02-28 to 2028-03-02");
        deliver(&mut app, old_reply);
        assert!(app.pending.is_some());
        assert!(app.history.is_empty());
        assert!(!app.answer_can_be_copied());
        app.key(Key::Enter);
        app.complete_work();
        assert!(app.pending.is_none());
        assert_eq!(app.history.len(), 1);
        assert_eq!(
            app.history[0].answer,
            "Calendar days, end minus start: 2028-03-02 - 2028-02-28 = 3"
        );
        assert!(
            app.last_answer.is_none(),
            "a labelled day span is not an implicit ANS number"
        );
    }

    #[test]
    fn queries_cancel_immediately_without_adopting_a_late_completion() {
        let mut app = held("convert: 12 in to cm");
        let reply = finish_job(&app);
        app.key(Key::Escape);
        deliver(&mut app, reply);
        assert!(app.pending.is_none());
        assert_eq!(app.analysis.outcome, Outcome::Nothing);
        assert!(app.line.is_empty());
        assert!(app.history.is_empty());
    }

    #[test]
    fn a_worker_start_failure_keeps_the_input_and_reports_without_calculating() {
        let mut app = held("");
        app.executor = crate::work::Executor::failed_start();
        paste(&mut app, "sum(sin(k),k,1,1000000)");
        assert!(app.executor.take_job().is_none());
        app.receive_work();
        assert_eq!(app.line.text(), "sum(sin(k),k,1,1000000)");
        assert_eq!(
            app.answer_text(),
            "This computer cannot start the calculation worker"
        );
        assert!(!app.answer_can_be_copied());
    }

    #[test]
    fn the_analysis_on_show_keeps_its_revision_until_the_latest_reply_replaces_it() {
        let mut app = typing("sin(z)");
        let shown = app.analysis_revision;
        let programs = app.programs.clone();
        assert!(
            programs.iter().any(Option::is_some),
            "a picture the card draws"
        );
        app.auto_complete.set(false);
        replace_paste(&mut app, "cos(z)");
        let reply = finish_job(&app);
        replace_paste(&mut app, "z^3");
        assert_eq!(app.analysis_revision, shown, "nothing new is on show yet");
        assert!(app
            .programs
            .iter()
            .zip(&programs)
            .all(|(now, before)| match (now, before) {
                (Some(now), Some(before)) => Arc::ptr_eq(now, before),
                (None, None) => true,
                _ => false,
            }));
        // A reply finished before replacement but delivered after it changes
        // nothing; work still running at replacement is cancelled instead.
        deliver(&mut app, reply);
        assert_eq!(app.analysis_revision, shown);
        app.complete_work();
        assert_eq!(app.analysis_revision, shown.wrapping_add(1));
        assert!(app.pending.is_none());
        let drawn = app.programs[1].as_ref().expect("z^3 is drawn in double");
        assert!(!Arc::ptr_eq(drawn, programs[1].as_ref().unwrap()));
        assert!(app.line.set_text(""));
        app.edited();
        assert_eq!(app.analysis_revision, shown.wrapping_add(2));
        assert!(app.programs.iter().all(Option::is_none));
        paste(&mut app, "sin(z)");
        app.complete_work();
        let before = app.analysis_revision;
        app.fail(crate::locale::error(
            "This computer cannot finish the calculation",
            &[],
        ));
        assert_eq!(app.analysis_revision, before.wrapping_add(1));
        assert!(app.programs.iter().all(Option::is_none));
    }

    #[test]
    fn a_pending_edit_keeps_the_plot_stage_and_has_no_history_targets() {
        let mut app = typing("12");
        app.record();
        type_in(&mut app, "x");
        app.auto_complete.set(false);
        replace_paste(&mut app, "x+1");
        let stage = app.layout().stage;
        app.pointer_moved(f64::from(stage.x + 20), f64::from(stage.y + 20));
        assert!(app.pending.is_some() && app.shows_plot());
        assert!(!matches!(app.hovered(), Some(Target::History(_))));
        assert!(!app.history_key(K::Tab, false));
        app.press();
        app.release();
        assert_eq!(app.line.text(), "x+1");
        let offset = app.history_scroll.offset();
        scroll_plain(&mut app, 1.0);
        assert_eq!(app.history_scroll.offset(), offset);
        assert!(Surface::painted(&app).has_colour(theme::CURVE));
        assert!(crate::inspect::inventory(&app, 256)
            .nodes
            .iter()
            .all(|n| n.role != "list-item"));
    }

    #[test]
    fn pending_feedback_preserves_the_answer_note_and_error_span() {
        for input in ["2+2", "1/0", "foo"] {
            let mut app = typing(input);
            let answer = app.answer_text();
            let note = app.note_text();
            let span = app.analysis.trouble_span();
            app.auto_complete.set(false);
            replace_paste(&mut app, "7");
            assert_eq!(app.answer_text(), answer);
            let mut surface = Surface::for_app(&app);
            for _ in 0..2 {
                surface.paint_app(&app);
            }
            assert_eq!(app.answer_text(), format!("{answer}  (updating…)"));
            assert_eq!(app.note_text(), note);
            assert_eq!(app.analysis.trouble_span(), span);
            assert!(!app.answer_can_be_copied());
        }
    }

    #[test]
    fn quick_analysis_replies_never_move_the_previous_answer_with_a_busy_marker() {
        let mut app = typing("2+2");
        let before = Surface::painted(&app);
        app.auto_complete.set(false);
        replace_paste(&mut app, "7");
        let mut first = Surface::for_app(&app);
        assert!(first.paint_app(&app));
        let area = app.layout().answer;
        for y in area.y..area.bottom() {
            for x in area.x..area.right() {
                assert_eq!(
                    first.pixel(x, y),
                    before.pixel(x, y),
                    "stationary answer at {x}, {y}"
                );
            }
        }
        assert_eq!(app.answer_text(), "= 4");
        assert!(!app.answer_can_be_copied());
        app.complete_work();
        assert!(!first.paint_app(&app));
        assert_eq!(app.answer_text(), "= 7");
        replace_paste(&mut app, "8");
        assert!(first.paint_app(&app));
        assert_eq!(app.answer_text(), "= 7");
        assert!(!first.paint_app(&app));
        assert_eq!(app.answer_text(), "= 7  (updating…)");
        replace_paste(&mut app, "9");
        assert!(!first.paint_app(&app));
        assert_eq!(
            app.answer_text(),
            "= 7  (updating…)",
            "replacing still-pending work keeps its established marker steady"
        );
    }

    #[test]
    fn appearance_changes_keep_plot_preparation_on_the_worker() {
        let mut app = typing("x");
        app.auto_complete.set(false);
        app.appearance_changed();
        app.request_plot(1);
        assert!(app.backdrop.scene_key().is_none());
        Surface::for_app(&app).paint_app(&app);
        assert!(app.backdrop.scene_key().is_none());
        assert!(app.backdrop.uses_worker());
        assert!(matches!(finish_job(&app), WorkResult::Plot(_)));
    }

    #[test]
    fn publishing_a_plot_returns_keyboard_focus_from_history_to_the_line() {
        let mut app = typing("12");
        app.record();
        app.auto_complete.set(false);
        replace_paste(&mut app, "x");
        assert!(app.history_key(K::Tab, false));
        app.complete_work();
        assert!(app.shows_plot());
        assert!(!app.history_focus);
        assert!(app.text_field().is_some());
    }

    #[test]
    fn pending_work_never_copies_or_records_an_older_answer() {
        let mut app = typing("2+2");
        app.auto_complete.set(false);
        replace_paste(&mut app, "sum(sin(k),k,1,10000000)");
        assert!(app.pending.is_some());
        assert!(!app.answer_can_be_copied());
        app.line.place_caret(app.line.text().len(), false);
        assert_eq!(app.copy_field_text().unwrap(), app.line.text());
        let obsolete = app.executor.take_job().unwrap();
        app.record();
        assert!(app.history.is_empty());
        replace_paste(&mut app, "6*7");
        assert!(
            app.executor.finish(obsolete).is_none(),
            "superseded work stops at its next checkpoint"
        );
        app.complete_work();
        assert_eq!(app.analysis.answer(), "= 42");
        assert!(app.history.is_empty(), "editing cancels deferred Enter");
        app.key(Key::Escape);
        assert!(app.pending.is_none());
        assert!(app.line.is_empty());
    }

    #[test]
    fn deferred_enter_and_repeated_ans_use_the_exact_fresh_revision() {
        let mut app = held("2");
        app.record();
        app.complete_work();
        assert_eq!(app.history.len(), 1);
        assert_eq!(app.last_answer, Some(2.0));
        paste(&mut app, "ANS^2");
        app.record();
        app.complete_work();
        assert_eq!(app.last_answer, Some(4.0));
        app.record();
        assert!(app.pending.is_some());
        app.complete_work();
        assert_eq!(app.last_answer, Some(16.0));
        assert_eq!(app.history.len(), 3);
        replace_paste(&mut app, "5+5");
        app.record();
        app.key(Key::Escape);
        app.complete_work();
        assert_eq!(app.history.len(), 3);
    }

    #[test]
    fn an_already_completed_old_answer_cannot_publish_after_an_edit() {
        let mut app = held("2+2");
        let old = finish_job(&app);
        replace_paste(&mut app, "6*7");
        deliver(&mut app, old);
        assert!(app.pending.is_some());
        assert!(
            app.answer_text().is_empty(),
            "the initial busy marker waits past the first frame"
        );
        app.complete_work();
        assert_eq!(app.analysis.answer(), "= 42");
    }

    #[test]
    fn fitting_uses_new_geometry_and_leaves_a_manually_changed_view_alone() {
        let mut app = held("x^2");
        let result = finish_job(&app);
        app.resized(900, 760);
        deliver(&mut app, result);
        assert!(app.view.follows());
        let before = app.plot_view();
        app.fit();
        let fit = finish_job(&app);
        app.view.stop_following(&before);
        app.view = app.view.clone().showing((23.0, 23.0), (5.0, 6.0));
        let manual = app.view.clone();
        deliver(&mut app, fit);
        assert_eq!(app.view, manual);
    }

    #[test]
    fn pointer_busy_hints_wait_past_one_frame_and_never_poll_a_held_reply() {
        for quick in [true, false] {
            let mut app = typing("x");
            let chart = crate::plot::chart(&app.plot_view());
            move_to_centre(&mut app, chart.plot);
            app.request_plot(1);
            let mut surface = Surface::for_app(&app);
            surface.paint_app(&app);
            let mut reference = Surface::for_app(&app);
            chart.paint_hint(&mut reference.canvas(), &app.text, "Calculating…");
            let mask: Vec<usize> = reference
                .bytes
                .chunks_exact(4)
                .enumerate()
                .filter_map(|(i, p)| {
                    (u32::from_le_bytes(p.try_into().unwrap()) == theme::TEXT_FAINT)
                        .then_some(i * 4)
                })
                .collect();
            assert!(!mask.is_empty());
            let marked = |surface: &Surface| {
                mask.iter()
                    .all(|i| surface.bytes[*i..*i + 4] == reference.bytes[*i..*i + 4])
            };
            app.auto_complete.set(false);
            nudge_pointer(&mut app, 6, 3);
            assert!(surface.paint_app(&app));
            assert!(
                !marked(&surface),
                "the first pointer frame has no busy text"
            );
            if quick {
                app.complete_work();
                // No idle frame separates these two completed pointer moves.
                nudge_pointer(&mut app, 6, 3);
                assert!(surface.paint_app(&app));
                assert!(
                    !marked(&surface),
                    "a quick reply gives the next move its own unmarked grace frame"
                );
                app.complete_work();
            }
            assert!(!surface.paint_app(&app));
            assert_eq!(
                marked(&surface),
                !quick,
                "only a reply still held after the first frame shows its hint"
            );
            if !quick {
                assert!(!surface.paint_app(&app));
                nudge_pointer(&mut app, 4, 2);
                assert!(!surface.paint_app(&app));
                assert!(
                    marked(&surface),
                    "replacing still-pending pointer work keeps its established marker steady"
                );
                app.complete_work();
                assert!(!surface.paint_app(&app));
                assert!(
                    !marked(&surface),
                    "the accepted reply removes its busy hint"
                );
            }
        }
    }

    #[test]
    fn a_retained_curve_follows_the_current_camera_while_pan_work_is_held() {
        let mut app = typing("x+1");
        let old_camera = app.plot_view();
        let world = (0.0, 1.0);
        let old_pixel = old_camera.to_window(world);
        let retained = app.backdrop.scene_for_test().unwrap();
        app.auto_complete.set(false);
        // Cross the line rather than moving along its fitted screen slope.
        app.view.pan_by(&old_camera, 0.0, 30.0);
        let current = app.plot_view();
        let moved_pixel = current.to_window(world);
        let surface = Surface::painted(&app);
        assert!(
            app.executor.take_job().is_some(),
            "the new pan scene is held"
        );
        assert!(Arc::ptr_eq(
            &retained,
            &app.backdrop.scene_for_test().unwrap()
        ));
        let curve_at = |(x, y): (f64, f64)| {
            surface.has_near(x.round() as i32, y.round() as i32, 1, theme::CURVE)
        };
        assert!(crate::plot::chart(&current)
            .plot
            .holds(moved_pixel.0, moved_pixel.1));
        assert!(
            curve_at(moved_pixel),
            "the retained curve must land at the current camera's projection"
        );
        assert!(
            !curve_at(old_pixel),
            "the old screen position no longer describes this point of the line"
        );
    }

    #[test]
    fn a_press_on_the_plot_is_the_windows_so_a_drag_from_its_numbers_pans() {
        let mut app = typing("x");
        let chart = crate::plot::chart(&app.plot_view());
        app.pointer_moved(f64::from(chart.plot.x + 4), f64::from(chart.plot.y + 4));
        app.dirty = false;
        app.press();
        assert!(
            app.dirty,
            "the window answers the press, which the shell then leaves to it"
        );
    }

    #[test]
    fn held_pan_and_pointer_work_keep_the_curve_and_readout_on_screen() {
        let mut app = typing("x");
        let chart = crate::plot::chart(&app.plot_view());
        move_to_centre(&mut app, chart.plot);
        app.request_plot(1);
        let key = app.backdrop.scene_key().unwrap();
        app.auto_complete.set(false);
        for pointer_only in [false, true] {
            if pointer_only {
                nudge_pointer(&mut app, 10, 3);
            } else {
                let placed = app.plot_view();
                app.view.pan_by(&placed, 10.0, 0.0);
            }
            let surface = Surface::painted(&app);
            assert_eq!(app.backdrop.scene_key(), Some(key));
            assert!(surface.has_colour(theme::CURVE));
            assert!(crate::plot::readout_box(&app.text, &plot_view(&app)).is_some());
            assert!(
                app.executor.take_job().is_some(),
                "the current scene is still pending"
            );
        }
    }

    #[test]
    fn card_domain_and_escape_pictures_do_not_wait_for_cpu_magnitude() {
        for input in ["z", "escape(w^2+z,w,0,60)", "x*y"] {
            let mut app = held(input);
            app.complete_work();
            app.backdrop.clear();
            app.backdrop.draw_on_card(true);
            app.request_plot(1);
            assert!(app.backdrop.scene_key().is_none());
            assert_eq!(app.backdrop.on_card(), input != "x*y");
            assert!(app.executor.take_job().is_some());
        }
    }

    #[test]
    fn held_plot_work_does_not_block_paint_pan_resize_or_escape() {
        let mut app = held("(sum(sin(k*t)/k,k,1,2000),t)");
        app.complete_work();
        app.backdrop.clear();
        app.requested_plot.set(None);
        app.request_plot(1);
        let obsolete = app.executor.take_job().unwrap();
        let (width, height) = (app.width, app.height);
        let mut surface = Surface::for_app(&app);
        assert!(
            surface.paint_app(&app),
            "a pending scene asks for one follow-up frame"
        );
        assert!(
            !surface.paint_app(&app),
            "a held reply does not poll after its busy hint is shown"
        );
        assert!(app.backdrop.scene_key().is_none());
        app.key(Key::View(Command::ZoomIn));
        app.resized(width + 100, height + 100);
        app.request_plot(2);
        assert!(app.executor.finish(obsolete).is_none());
        app.key(Key::Escape);
        assert!(app.pending.is_none());
        drop(app);
    }

    #[test]
    fn current_scene_is_reused_and_every_painted_component_fences_old_replies() {
        let mut app = typing("x");
        app.auto_complete.set(false);
        app.backdrop.clear();
        app.requested_plot.set(None);
        app.request_plot(1);
        let result = finish_job(&app);
        deliver(&mut app, result);
        let key = app.backdrop.scene_key().unwrap();
        app.request_plot(1);
        assert!(app.executor.take_job().is_none());
        assert_eq!(app.backdrop.scene_key(), Some(key));
        for change in 0..4 {
            app.requested_plot.set(None);
            app.request_plot(1);
            let result = finish_job(&app);
            let retained = app.backdrop.scene_for_test().unwrap();
            let WorkResult::Plot(ref late) = result else {
                panic!("a plot reply")
            };
            assert!(!Arc::ptr_eq(&retained, late));
            match change {
                0 => app.resized(app.width + 20, app.height + 20),
                1 => app.key(Key::View(Command::ZoomIn)),
                2 => app.backdrop.draw_on_card(true),
                _ => app.text.set_scale(2),
            }
            app.request_plot(if change == 3 { 2 } else { 1 });
            deliver(&mut app, result);
            assert!(
                Arc::ptr_eq(&retained, &app.backdrop.scene_for_test().unwrap()),
                "component {change}: the retained scene object must survive the refused reply"
            );
            assert_eq!(
                app.backdrop.scene_key(),
                Some(key),
                "component {change}: late reply cannot replace the retained scene"
            );
        }
    }

    #[test]
    fn shared_copy_keeps_answer_copy_until_input_text_is_selected() {
        let mut app = app();
        app.line.insert("2+2");
        app.edited();
        assert_eq!(app.copy_field_text().as_deref(), Some("4e0"));
        app.line.select_all();
        assert_eq!(app.copy_field_text().as_deref(), Some("2+2"));
    }

    #[test]
    fn typing_a_calculation_answers_it_as_it_is_typed() {
        let app = typing("2+2");
        assert_eq!(app.line.text(), "2+2");
        assert_eq!(app.analysis.outcome, Outcome::Value(4.0));
        assert_eq!(app.analysis.answer(), "= 4");
        assert!(!app.shows_plot());
    }

    #[test]
    fn typing_a_name_turns_the_window_into_a_plot() {
        let app = typing("x^2");
        assert!(app.shows_plot());
        assert_eq!(app.analysis.drawing(), Some(Drawing::Curve(Var::X)));
        let (_, _, bottom, top) = seen(&app);
        assert!(
            bottom > -20.0 && top > 50.0,
            "a parabola that never goes below zero was fitted to {bottom}..{top}"
        );
    }

    #[test]
    fn a_one_name_equation_fits_both_of_its_curves() {
        let app = typing("0.001x = 100");
        assert_eq!(app.analysis.drawing(), Some(Drawing::Equation(Var::X)));
        let (_, _, bottom, top) = seen(&app);
        assert!(
            bottom < 0.0 && top > 100.0,
            "both y = 0.001x and y = 100 are visible in {bottom}..{top}"
        );
    }

    #[test]
    fn the_camera_is_left_alone_once_it_has_been_moved_by_hand() {
        let mut app = typing("x^2");
        let stage = app.layout().stage;
        move_to_centre(&mut app, stage);
        scroll_plain(&mut app, -3.0);
        let zoomed = app.plot_view();
        type_in(&mut app, "+1");
        assert_eq!(
            app.plot_view(),
            zoomed,
            "a person who zoomed in did not ask to be moved, and the half-typed \
             `x^2+` in the middle of it is not a reason to move them either"
        );

        type_in(&mut app, "+y");
        assert_eq!(app.analysis.drawing(), Some(Drawing::Field));
        assert!(app.plot_view() != zoomed && crate::camera::square(app.plot_view().scale()));
    }

    #[test]
    fn a_two_name_equation_is_looked_at_square_so_a_circle_is_round() {
        let app = typing("x^2+y^2=9");
        assert_eq!(app.analysis.drawing(), Some(Drawing::Contour));
        assert!(crate::camera::square(app.plot_view().scale()));
    }

    #[test]
    fn the_keys_type_and_the_function_keys_bring_their_brackets() {
        let mut digits = app();
        for action in [Action::Type("7"), Action::Type("\u{d7}"), Action::Type("6")] {
            press_key(&mut digits, action);
        }
        assert_eq!(digits.line.text(), "7\u{d7}6");
        assert_eq!(digits.analysis.outcome, Outcome::Value(42.0));

        let mut with_brackets = app();
        press_key(&mut with_brackets, Action::Wrap("sin(", ")"));
        assert_eq!(with_brackets.line.text(), "sin()");
        press_key(&mut with_brackets, Action::Type("0"));
        assert_eq!(with_brackets.line.text(), "sin(0)");
        assert_eq!(with_brackets.analysis.outcome, Outcome::Value(0.0));
    }

    #[test]
    fn the_clearing_keys_take_back_what_was_typed() {
        let mut app = typing("123");
        press_key(&mut app, Action::Rub);
        assert_eq!(app.line.text(), "12");
        press_key(&mut app, Action::Clear);
        assert_eq!(app.line.text(), "");
        assert_eq!(app.analysis.outcome, Outcome::Nothing);
    }

    #[test]
    fn the_angle_key_changes_what_the_same_line_answers() {
        let mut app = typing("sin(30)");
        assert_eq!(app.angle, Angle::Radians);
        let in_radians = app.analysis.answer();
        press_key(&mut app, Action::Angle);
        assert_eq!(app.angle, Angle::Degrees);
        assert_eq!(app.analysis.answer(), "= 0.5");
        assert_ne!(app.analysis.answer(), in_radians);
    }

    #[test]
    fn copied_answers_and_history_values_are_fixed_while_the_screen_is_regional() {
        with_all_regions(|_| {
            let mut app = typing("1234.5");
            assert_eq!(app.copy_field_text().as_deref(), Some("1.2345e3"));
            let displayed = app.analysis.history_display().unwrap();
            app.key(Key::Enter);
            assert_eq!(app.history[0].answer, "1.2345e3");
            assert_eq!(app.history[0].shown_answer(), displayed);
        });
    }

    #[test]
    fn an_lcm_past_every_whole_number_type_is_entered_and_used_through_ans() {
        let mut app = typing("lcm(4503599627370496,4503599627370495,4503599627370497)");
        app.key(Key::Enter);
        // 2^52 (2^104 - 1) is 2^156 to the nearest double.
        let expected = 2f64.powi(156);
        assert_eq!(app.last_answer.map(f64::to_bits), Some(expected.to_bits()));
        type_in(&mut app, "ANS/2^156");
        assert_eq!(app.analysis.outcome, Outcome::Value(1.0));
    }

    #[test]
    fn a_pasted_exponent_with_a_unicode_minus_is_kept_and_means_the_same_number() {
        let mut app = app();
        paste(&mut app, "2e\u{2212}3");
        assert_eq!(app.line.text(), "2e\u{2212}3");
        let Outcome::Value(pasted) = app.analysis.outcome else {
            panic!("a number: {:?}", app.analysis.outcome);
        };
        assert_eq!(pasted.to_bits(), 2e-3f64.to_bits());
        app.key(Key::Enter);
        assert_eq!(app.history[0].input, "2e\u{2212}3");
    }

    #[test]
    fn entering_a_line_keeps_it_and_leaves_it_ready_to_be_replaced() {
        let mut app = typing("6*7");
        app.key(Key::Enter);
        assert_eq!(
            app.history.first(),
            Some(&Entry {
                display_message: None,
                display_detail: None,
                history_value: None,
                input: "6*7".to_owned(),
                display_answer: Some("42".to_owned()),
                answer: "4.2e1".to_owned()
            })
        );
        assert_eq!(app.last_answer, Some(42.0));
        assert!(app.line.has_selection(), "and the line is ready to go");
        type_in(&mut app, "1");
        assert_eq!(app.line.text(), "1", "so typing starts a new calculation");
    }

    #[test]
    fn the_answer_key_types_the_name_that_stands_for_the_last_answer() {
        let mut app = typing("6*7");
        app.key(Key::Enter);
        press_key(&mut app, Action::Clear);
        press_key(&mut app, Action::Answer);
        assert_eq!(app.line.text(), "ANS");
        assert_eq!(app.analysis.outcome, Outcome::Value(42.0));
        press_key(&mut app, Action::Type("+"));
        press_key(&mut app, Action::Type("1"));
        assert_eq!(app.analysis.outcome, Outcome::Value(43.0));
    }

    #[test]
    fn ans_is_the_answer_before_the_line_rather_than_the_digits_it_was_shown_to() {
        let mut app = typing("1/3");
        assert_eq!(app.analysis.answer(), "= 0.333333333333");
        app.key(Key::Enter);
        type_in(&mut app, "ANS*3");
        assert_eq!(
            app.analysis.answer(),
            "= 1",
            "three thirds is one; three of the twelve digits it was shown to \
             would have been 0.999999999996"
        );
    }

    #[test]
    fn entering_the_same_line_again_works_it_out_from_the_answer_it_just_gave() {
        let mut app = typing("1+1");
        app.key(Key::Enter);
        assert_eq!(app.last_answer, Some(2.0));
        type_in(&mut app, "ANS\u{b2}");
        assert_eq!(app.analysis.outcome, Outcome::Value(4.0));
        for expected in [4.0, 16.0, 256.0, 65_536.0] {
            app.key(Key::Enter);
            assert_eq!(app.last_answer, Some(expected));
            assert_eq!(
                app.analysis.outcome,
                Outcome::Value(expected),
                "the answer on show is the one that was just entered"
            );
            assert_eq!(
                app.history.last().unwrap().answer,
                crate::format::copied_number(expected)
            );
        }
        assert_eq!(
            app.line.text(),
            "ANS\u{b2}",
            "and the line is still the line"
        );
    }

    #[test]
    fn a_pasted_calculation_answers_the_complete_line_beyond_the_old_cap() {
        let input = format!("{}1+2 ", "1+".repeat(255));
        assert_eq!(input.len(), 514);
        let mut app = app();
        paste(&mut app, &input);
        assert_eq!(app.line.text(), input);
        assert_eq!(app.analysis.outcome, Outcome::Value(258.0));
    }

    #[test]
    fn ans_before_there_is_an_answer_says_so_rather_than_standing_for_nothing() {
        let app = typing("ANS+1");
        assert_eq!(
            app.analysis.answer(),
            "ANS is the answer before this line, and there is not one yet"
        );
        assert_eq!(app.analysis.trouble_span(), Some((0, 3)));
    }

    #[test]
    fn a_solved_equation_leaves_its_one_solution_as_the_answer_to_use_next() {
        let mut app = typing("2x=7");
        app.key(Key::Enter);
        assert_eq!(app.last_answer, Some(3.5));
        assert_eq!(app.history[0].answer, "x = 3.5e0");
    }

    #[test]
    fn unresolved_and_multiple_solutions_keep_the_previous_ans_and_the_entered_line() {
        let mut app = typing("42");
        app.key(Key::Enter);
        for input in [
            "exp(x) = 2",
            "(x-1)^2 = 2^-200",
            "(x^2-2)/(x-sqrt(2)) = 0",
            "x*2^1000 = 2^-100",
            "x/2^1000 = 2^1000",
            "(x^2-1)^2 + 1e-15 = 0",
            "(x-1)*(x-2)*(x-3)*(x-4)*(x-5)*(x-6)*(x-7)*(x-8)*(x-9) = 0",
        ] {
            type_in(&mut app, input);
            let answer = app.analysis.recordable().unwrap();
            let shown = app.analysis.answer();
            assert_eq!(app.analysis.single_solution(), None, "{input}");
            app.key(Key::Enter);
            assert_eq!(app.last_answer, Some(42.0), "{input}");
            let entry = app.history.last().unwrap();
            assert_eq!(entry.input, input);
            assert_eq!(entry.answer, answer);
            assert_eq!(entry.shown_answer(), shown);
        }
        type_in(&mut app, "ANS+1");
        assert_eq!(app.analysis.outcome, Outcome::Value(43.0));
    }

    #[test]
    fn a_repeated_root_is_one_answer_but_one_shown_of_several_is_not() {
        let mut app = typing("(x-3)^2 = 0");
        app.key(Key::Enter);
        assert_eq!(app.last_answer, Some(3.0));
        type_in(&mut app, "ANS+1");
        assert_eq!(app.analysis.outcome, Outcome::Value(4.0));

        // The total is authoritative even if only one representative is kept.
        let mut analysis = (*app.analysis).clone();
        analysis.outcome = Outcome::Solved {
            var: Var::X,
            solution: crate::solve::Solution::Certified {
                values: vec![9.0],
                multiplicities: vec![1],
                total: 2,
            },
        };
        app.analysis = Arc::new(analysis);
        assert_eq!(app.answer_number(), None);
    }

    #[test]
    fn every_entry_remains_reachable_by_wheel_keyboard_and_scrollbar() {
        let mut app = typing("0");
        record_numbers(&mut app, 0..100);
        assert_eq!(app.history.len(), 100);
        for (number, entry) in app.history.iter().enumerate() {
            assert_eq!(entry.input, number.to_string());
            assert_eq!(entry.answer, crate::format::copied_number(number as f64));
            let display = crate::format::number(number as f64);
            assert_eq!(entry.shown_answer(), display);
            assert_eq!(
                entry.display_answer,
                (display != entry.answer).then_some(display)
            );
        }
        app.resized(app.width, 300);
        assert!(app.visible_history().count() <= crate::layout::history_rows(app.layout().stage));
        let stage = app.layout().stage;
        app.pointer_moved(f64::from(stage.x + 10), f64::from(stage.y + 10));
        scroll_plain(&mut app, 3.0);
        assert!(app.history_scroll.offset() > 0);
        assert!(app.history_key(K::Tab, false));
        assert!(app.history_key(K::End, false));
        assert_eq!(app.history_cursor, Some(HistoryId(0)));
        assert!(app.visible_history().any(|(id, _)| id == HistoryId(0)));
        assert!(app.history_key(K::Enter, false));
        assert_eq!(app.line.text(), "0");
        assert!(!app.history_focus);
        let bar = app.history_bar();
        app.pointer_moved(f64::from(bar.track.x + 2), f64::from(bar.track.y + 2));
        app.press();
        app.pointer_moved(
            f64::from(bar.track.x + 2),
            f64::from(bar.track.y + bar.track.height - 1),
        );
        app.release();
        assert_eq!(app.history_scroll.offset(), app.history_extent().furthest());
        for (id, row) in app.visible_history() {
            assert_eq!(
                app.target_at(f64::from(row.x + 1), f64::from(row.y + 1)),
                Some(Target::History(id))
            );
        }
    }

    #[test]
    fn a_held_history_press_does_not_recall_a_new_or_identical_row_at_the_same_place() {
        for (b, a) in [("12", "34"), ("12", "12")] {
            let mut app = typing(b);
            app.record();
            type_in(&mut app, a);
            app.record();
            let row = app.visible_history().next().unwrap().1;
            app.pointer_moved(f64::from(row.x + 1), f64::from(row.y + 1));
            app.press();
            app.record();
            type_in(&mut app, "7");
            app.release();
            assert_eq!(app.line.text(), "7");
            assert_eq!(app.history.len(), 3);
        }
    }

    #[test]
    fn a_wheel_during_a_history_hold_recalls_only_the_same_entry_under_the_pointer() {
        let mut app = typing("0");
        record_numbers(&mut app, 0..30);
        let row = app.visible_history().next().unwrap().1;
        app.pointer_moved(f64::from(row.x + 1), f64::from(row.y + 1));
        for back in [false, true] {
            app.press();
            scroll_plain(&mut app, 1.0);
            if back {
                scroll_plain(&mut app, -1.0);
            }
            replace_type(&mut app, "7");
            let pressed =
                app.history.len() - 1 - app.history_scroll.offset() + if back { 0 } else { 3 };
            app.release();
            assert_eq!(
                app.line.text(),
                if back {
                    &app.history[pressed].input
                } else {
                    "7"
                }
            );
        }
    }

    #[test]
    fn history_navigation_and_fractional_wheel_follow_the_visible_viewport() {
        let mut app = typing("0");
        record_numbers(&mut app, 0..100);
        let row = app.visible_history().next().unwrap().1;
        app.pointer_moved(f64::from(row.x + 1), f64::from(row.y + 1));
        let wheel = |app: &mut App, part: f64| {
            app.wheel(
                &PointerEventKind::Axis {
                    time: 0,
                    horizontal: AxisScroll::default(),
                    vertical: AxisScroll {
                        absolute: part * f64::from(theme::history_row_height()),
                        ..Default::default()
                    },
                    source: None,
                },
                TextFieldModifiers::default(),
            )
        };
        wheel(&mut app, 0.4);
        assert_eq!(app.history_scroll.offset(), 0);
        wheel(&mut app, 0.7);
        assert_eq!(app.history_scroll.offset(), 1);
        assert!(app.history_key(K::Tab, false));
        for (key, row) in [
            (K::Home, 0),
            (K::Down, 1),
            (K::Up, 0),
            (K::PageDown, app.history_extent().viewport),
            (K::PageUp, 0),
            (K::End, 99),
            (K::Up, 98),
        ] {
            assert!(app.history_key(key, false));
            assert_eq!(app.history_cursor, Some(HistoryId(99 - row)));
            assert!(app
                .visible_history()
                .any(|(id, _)| Some(id) == app.history_cursor));
        }
        assert!(app.history_key(K::Escape, false));
        assert!(!app.history_focus);
        assert!(app.history_key(K::Tab, false));
        assert!(app.history_key(K::Tab, true));
        assert!(!app.history_focus);
    }

    #[test]
    fn history_reveals_its_cursor_after_resize_divider_and_larger_text() {
        use seeddesk_app_window::shell::{PointerEvent, BTN_LEFT};
        use seeddesk_ui::appearance;
        let mut app = typing("0");
        record_numbers(&mut app, 0..80);
        app.history_key(K::Tab, false);
        app.history_key(K::End, false);
        app.resized(app.width, 900);
        let check = |app: &App| {
            assert!(app.history_scroll.offset() <= app.history_extent().furthest());
            assert!(app
                .visible_history()
                .any(|(id, _)| Some(id) == app.history_cursor));
        };
        check(&app);
        app.keypad_split.take_keys();
        assert!(app.divider_key(K::Up, false));
        check(&app);
        let grip = app.layout().split.grip;
        let at = (f64::from(grip.x + 2), f64::from(grip.y + 2));
        for (pos, kind) in [
            (
                at,
                PointerEventKind::Press {
                    button: BTN_LEFT,
                    serial: 1,
                    time: 1,
                },
            ),
            ((at.0, at.1 + 40.0), PointerEventKind::Motion { time: 2 }),
            (
                (at.0, at.1 + 40.0),
                PointerEventKind::Release {
                    button: BTN_LEFT,
                    serial: 3,
                    time: 3,
                },
            ),
        ] {
            app.divider_pointer(&PointerEvent {
                position: pos,
                kind,
            });
            check(&app);
        }
        {
            let _restore = RestoreAppearance::capture();
            let mut large = appearance::current();
            large.preferences.text_size = appearance::TextSize::LARGEST;
            appearance::adopt(large);
            app.appearance_changed();
            check(&app);
        }
        let height = (100..600)
            .find(|height| {
                let stage = crate::layout::of(app.width, *height, &app.keypad_split).stage;
                stage.height > 0 && stage.height < theme::history_row_height()
            })
            .expect("a one-row stage");
        app.resized(app.width, height);
        assert_eq!(app.history_extent().viewport, 1);
        check(&app);
        app.history_key(K::Home, false);
        check(&app);
        app.history_key(K::Down, false);
        check(&app);
        app.history_focus = false;
        app.history_scroll
            .set(usize::MAX, super::Extent::new(1000, 1));
        let before = app.history_scroll.within(app.history_extent());
        app.record();
        assert_eq!(
            app.history_scroll.offset(),
            (before + usize::from(before != 0)).min(app.history_extent().furthest())
        );
    }

    #[test]
    fn a_line_from_the_list_can_be_put_back_by_pressing_it() {
        let mut app = typing("6*7");
        app.key(Key::Enter);
        press_key(&mut app, Action::Clear);
        let row = crate::layout::history_row(app.layout().stage, 0);
        move_to_centre(&mut app, row);
        assert_eq!(app.hovered(), Some(Target::History(HistoryId(0))));
        app.press();
        app.release();
        assert_eq!(app.line.text(), "6*7");
    }

    #[test]
    fn clicking_the_answer_copies_its_value_without_the_display_equals_sign() {
        let mut app = typing("730169/10");
        assert_eq!(app.analysis.answer(), "= 73016.9");
        app.line.place_caret(0, false);
        app.line.place_caret(1, true);

        let answer = app.layout().answer;
        move_to_centre(&mut app, answer);
        assert_eq!(app.hovered(), Some(Target::Answer));
        app.press();
        assert_eq!(
            app.release(),
            Some(super::Copy::Text("7.30169e4".to_owned())),
            "the explicit answer click does not copy the selected input"
        );
    }

    #[test]
    fn an_empty_or_invalid_answer_is_not_a_clipboard_target() {
        for mut app in [app(), typing("2+")] {
            let answer = app.layout().answer;
            move_to_centre(&mut app, answer);
            assert_eq!(app.hovered(), None);
            app.press();
            assert_eq!(app.release(), None);
        }
    }

    #[test]
    fn what_arrives_from_the_clipboard_is_typed_into_the_line() {
        let mut app = typing("2*");
        paste(&mut app, "(3+4)");
        assert_eq!(app.line.text(), "2*(3+4)");
        assert_eq!(app.analysis.outcome, Outcome::Value(14.0));
        paste(&mut app, "\n\t");
        assert_eq!(app.line.text(), "2*(3+4)", "and a pasted line break is not");
        paste(&mut app, "+1\n\n+1000");
        assert_eq!(
            app.history.len(),
            1,
            "a paste of two lines enters the first"
        );
        assert_eq!(app.history.get(0).unwrap().input, "2*(3+4)+1");
        assert_eq!(app.line.text(), "+1000", "and leaves the last on the line");
    }

    #[test]
    fn a_pasted_set_of_definitions_is_entered_line_after_line() {
        let mut app = typing("");
        paste(
            &mut app,
            "a(p, q, u, v) = (-29.43 sin(p) - 9.81 sin(p - 2q) - 2 sin(p - q) (v^2 + u^2 cos(p - q))) / (3 - cos(2p - 2q))\n\
             b(p, q, u, v) = 2 sin(p - q) (2u^2 + 19.62 cos(p) + v^2 cos(p - q)) / (3 - cos(2p - 2q))\n\
             flow((u, v, a(p, q, u, v), b(p, q, u, v)), (p, q, u, v), (x, y, 0, 0), 10)\n",
        );
        assert_eq!(app.history.len(), 2, "both definitions are entered");
        assert_eq!(app.definitions.len(), 2);
        assert!(app.line.text().starts_with("flow("), "{}", app.line.text());
        assert_eq!(app.analysis.drawing(), Some(Drawing::Phase));
        assert!(app.queued.is_empty());
        let mut stopped = typing("");
        paste(&mut stopped, "1 +\n2\n3");
        assert!(stopped.history.is_empty());
        assert_eq!(stopped.line.text(), "1 +");
        assert!(stopped.queued.is_empty());
    }

    #[test]
    fn cutting_takes_the_line_when_there_is_no_selection() {
        let mut keys = Input::new(Clipboard::default());
        let mut app = typing("6*7");
        assert!(keys.key(&mut app, 0x78, None, control()));
        assert_eq!(
            app.line.selected_text(),
            "6*7",
            "the cut takes the whole line, which a clipboard would carry away"
        );
        app.line.place_caret(1, false);
        app.line.place_caret(2, true);
        app.select_cut();
        assert_eq!(
            app.line.selected_text(),
            "*",
            "but a selection is a selection"
        );
    }

    #[test]
    fn the_wheel_zooms_the_plot_and_leaves_everything_else_alone() {
        let mut app = typing("x^2");
        let stage = app.layout().stage;
        move_to_centre(&mut app, stage);
        let before = app.plot_view();
        scroll_plain(&mut app, -1.0);
        assert!(app.plot_view().scale().0 > before.scale().0, "up is closer");
        scroll_plain(&mut app, 1.0);
        assert!(
            (app.plot_view().scale().0 - before.scale().0).abs() < 1e-9,
            "and back"
        );

        scroll(&mut app, -1.0, control());
        assert!(app.plot_view().scale().0 > before.scale().0);
        assert!(
            (app.plot_view().scale().1 - before.scale().1).abs() < 1e-9,
            "one axis only"
        );

        let keypad = app.layout().keypad;
        app.pointer_moved(f64::from(keypad.x + 5), f64::from(keypad.y + 5));
        let steady = app.plot_view();
        scroll_plain(&mut app, -1.0);
        assert_eq!(app.plot_view(), steady);
    }

    #[test]
    fn a_box_drawn_with_the_second_button_becomes_the_view() {
        let mut app = typing("x^2");
        let stage = app.layout().stage;
        let corner =
            |app: &App, x: i32, y: i32| app.plot_view().to_content((f64::from(x), f64::from(y)));
        let (from, to) = (
            (stage.x + 40, stage.y + 30),
            (stage.x + stage.width / 2, stage.y + stage.height - 20),
        );
        let (left, top) = corner(&app, from.0, from.1);
        let (right, bottom) = corner(&app, to.0, to.1);
        app.pointer_moved(f64::from(from.0), f64::from(from.1));
        app.press_box();
        app.pointer_moved(f64::from(to.0), f64::from(to.1));
        assert_eq!(app.boxing, Some(from), "the box is drawn while it is held");
        app.release_box();
        assert_eq!(app.boxing, None);
        let close = |a: f64, b: f64| (a - b).abs() < 1e-9 * a.abs().max(1.0);
        let (now_left, now_top) = corner(&app, stage.x, stage.y);
        let (now_right, now_bottom) = corner(&app, stage.right(), stage.bottom());
        assert!(
            close(now_left, left) && close(now_right, right),
            "{now_left} {now_right}"
        );
        assert!(
            close(now_top, top) && close(now_bottom, bottom),
            "{now_top} {now_bottom}"
        );
        let zoomed = app.plot_view();
        drag_box(&mut app, to, (to.0 + 2, to.1 + 2));
        assert_eq!(app.plot_view(), zoomed, "a click is not a box");

        let mut app = typing("sin(x*y)");
        drag_box(&mut app, from, (to.0, from.1 + 20));
        assert!(
            (app.plot_view().scale().0 - app.plot_view().scale().1).abs()
                < 1e-12 * app.plot_view().scale().0.abs(),
            "{:?}",
            app.plot_view()
        );
    }

    #[test]
    fn dragging_the_plot_moves_the_plane_under_it() {
        let mut app = typing("x^2");
        let middle = centre(app.layout().stage);
        app.pointer_moved(middle.0, middle.1);
        let before = app.plot_view().at().0;
        app.press();
        app.pointer_moved(middle.0 + 40.0, middle.1);
        assert!(
            app.plot_view().at().0 < before,
            "the plane came with the drag"
        );
        app.release();
        let after = app.plot_view().at().0;
        app.pointer_moved(middle.0 + 80.0, middle.1);
        assert_eq!(app.plot_view().at().0, after, "and stops when it is let go");
    }

    /// Guards that the input line, caret, pointer hit-testing, and error mark all measure in the
    /// theme's numerals font face so positions stay aligned.
    #[test]
    fn the_typed_line_is_set_and_measured_in_the_theme_s_face_for_numerals() {
        use seeddesk_ui::appearance::theme::{Face, Faces, Published, Theme, ThemeName};
        use seeddesk_ui::appearance::{self, Accent, Snapshot};

        let _restore = RestoreAppearance::capture();
        appearance::adopt(Snapshot::default());
        let mut app = typing("12+34");
        let size = theme::typing_text_size();
        let original = app.text_field().expect("a field").span(0, 5);
        assert!(
            (original.1 - original.0).abs_diff(app.text.measure("12+34", size)) <= 1,
            "Original sets the line as the window's text"
        );
        assert_eq!(
            app.numerals.measure("12+34", size),
            app.text.measure("12+34", size)
        );

        let mut theme = Theme::original();
        theme.name = "numerals".to_owned();
        theme.typography.faces = Faces {
            heading: Face::Orbitron,
            display: Face::Orbitron,
            monospace: Face::JetbrainsMono,
            ..Faces::ORIGINAL
        };
        let mut snapshot = Snapshot::default();
        snapshot.preferences.theme = ThemeName::new("numerals").expect("a theme's name");
        snapshot.theme = Some(Arc::new(Published {
            accent: Accent::ORIGINAL,
            theme,
        }));
        appearance::adopt(snapshot);
        assert_eq!(
            app.numerals.measure("12+34", size),
            app.text.display().measure("12+34", size),
            "the line is measured in the face for numerals"
        );
        let view = app.text_field().expect("a field");
        for end in 1..=5 {
            let (from, to) = view.span(0, end);
            let drawn = app.text.display().measure(&"12+34"[..end], size);
            assert!(
                (to - from).abs_diff(drawn) <= 1,
                "the caret after {end} characters stands where Orbitron puts them"
            );
        }
        assert_ne!(
            view.span(0, 5),
            original,
            "the line is set in the face for numerals"
        );
        let (start, end) = view.span(3, 4);
        let x = (start + end) / 2 + 2;
        assert_eq!(view.index_at(f64::from(x)), 4);
        let y = view.area.y + 2;
        let mut pointer = Input::new(Clipboard::default());
        assert!(pointer.press(&mut app, f64::from(x), f64::from(y), false));
        assert_eq!(app.line.caret(), 4);
    }

    #[test]
    fn a_click_in_the_typed_line_puts_the_caret_there() {
        let mut pointer = Input::new(Clipboard::default());
        let mut app = typing("12+34");
        let field = app.layout().field;
        let y = f64::from(field.y + 4);
        assert!(
            pointer.press(&mut app, f64::from(field.x + 2), y, false),
            "the margin of the box is the line's too"
        );
        assert_eq!(app.line.caret(), 0);
        assert!(pointer.motion(&mut app, f64::from(field.right() - 4)));
        assert!(app.line.has_selection(), "and dragging selects");
        assert!(pointer.release(&mut app));
        assert_eq!(app.line.selected_text(), "12+34");
        assert!(
            !pointer.press(
                &mut app,
                f64::from(field.x + 2),
                f64::from(field.bottom() + 2),
                false
            ),
            "and below the box is not the line"
        );
    }

    #[test]
    fn the_escape_key_throws_the_line_away_and_the_fit_key_puts_the_plot_back() {
        let mut app = typing("x^2");
        let fitted = app.plot_view();
        scroll_plain(&mut app, -1.0);
        let stage = app.layout().stage;
        app.pointer_moved(f64::from(stage.x + 10), f64::from(stage.y + 10));
        scroll_plain(&mut app, -1.0);
        assert_ne!(app.plot_view(), fitted);
        app.key(Key::View(Command::Fit));
        assert_eq!(app.plot_view(), fitted);

        app.key(Key::Escape);
        assert_eq!(app.line.text(), "");
        assert!(!app.shows_plot());
    }

    #[test]
    fn a_key_pressed_and_dragged_off_does_nothing() {
        let mut app = app();
        let area = keypad::area_of(app.layout().keypad, key_index(Action::Type("7")));
        move_to_centre(&mut app, area);
        app.press();
        app.pointer_moved(f64::from(area.x + area.width / 2), f64::from(area.y - 40));
        app.release();
        assert_eq!(app.line.text(), "", "letting go elsewhere types nothing");
    }

    #[test]
    fn every_key_of_the_keypad_does_something_or_says_why_not() {
        for (index, key) in keypad::KEYS.iter().enumerate() {
            let mut app = app();
            app.act(key.action);
            let did_something = !app.line.is_empty()
                || app.angle != Angle::Radians
                || matches!(key.action, Action::Rub | Action::Clear | Action::Enter);
            assert!(did_something, "key {index} ({}) did nothing", key.label);
        }
    }

    #[test]
    fn a_path_is_looked_at_square_with_the_whole_of_it_in_view() {
        let app = typing("(3cos t, sin t)");
        assert_eq!(app.analysis.drawing(), Some(Drawing::Path));
        assert_eq!(
            app.plot_view().scale().0,
            app.plot_view().scale().1,
            "an ellipse stays one"
        );
        let (left, right, bottom, top) = seen(&app);
        assert!(left < -3.0 && right > 3.0 && bottom < -1.0 && top > 1.0);
    }

    #[test]
    fn an_entered_definition_is_kept_for_every_line_after_it() {
        let mut app = typing("a = 4");
        app.key(Key::Enter);
        assert_eq!(app.definitions.len(), 1);
        assert_eq!(
            app.history[0],
            Entry {
                display_message: None,
                display_detail: None,
                history_value: None,
                input: "a = 4".to_owned(),
                answer: "a = 4e0".to_owned(),
                display_answer: Some("a = 4".to_owned()),
            }
        );
        enter(&mut app, "f(x) = a x^2");
        type_in(&mut app, "f(3)");
        assert_eq!(app.analysis.outcome, Outcome::Value(36.0));
        app.key(Key::Enter);
        enter(&mut app, "a = 1");
        assert_eq!(app.definitions.len(), 2, "a is replaced, not added");
        type_in(&mut app, "f(3) + a");
        assert_eq!(
            app.analysis.outcome,
            Outcome::Value(37.0),
            "f keeps the a it was defined with"
        );
    }

    #[test]
    fn recorded_derivatives_keep_their_x_and_y_parameters() {
        let mut app = typing("f(x)=diff(x^2,x)");
        app.key(Key::Enter);
        type_in(&mut app, "f(3)");
        assert_eq!(app.analysis.outcome, Outcome::Value(6.0));
        replace_type(&mut app, "g(y)=derivative(y^3,y)");
        app.key(Key::Enter);
        type_in(&mut app, "g(2)");
        assert_eq!(app.analysis.outcome, Outcome::Value(12.0));
    }

    #[test]
    fn an_escape_picture_opens_on_the_points_that_never_run_away() {
        let app = typing("escape(w^2 + z, w, 0, 60)");
        assert_eq!(app.analysis.drawing(), Some(Drawing::Escape));
        assert_eq!(app.plot_view().scale().0, app.plot_view().scale().1);
        let (left, right, bottom, top) = seen(&app);
        assert!(left < -2.0 && right > 0.25, "{left} to {right}");
        assert!(bottom < -1.0 && top > 1.0, "{bottom} to {top}");
        assert!(right - left < 9.0, "and not much more: {left} to {right}");
    }

    #[test]
    fn the_wheel_over_a_digit_of_the_line_changes_the_number_and_keeps_the_view() {
        let mut app = typing("escape(w^2 - 0.8 + 0.156i, w, z, 100)");
        app.fit();
        let camera = app.plot_view();
        let serial = app.serial;
        let index = app.line.text().find("6i").expect("the six");
        let view = app.text_field().expect("a field");
        let (from, to) = view.span(index, index + 1);
        app.pointer_moved(f64::from(from + to) / 2.0, f64::from(view.area.centre_y()));
        scroll_plain(&mut app, -1.0);
        assert_eq!(app.line.text(), "escape(w^2 - 0.8 + 0.157i, w, z, 100)");
        assert!(app.serial > serial, "worked out again");
        assert_eq!(
            app.plot_view(),
            camera,
            "and looked at through the same view"
        );
        scroll_plain(&mut app, 0.4);
        assert_eq!(app.line.text(), "escape(w^2 - 0.8 + 0.157i, w, z, 100)");
        scroll_plain(&mut app, 0.7);
        assert_eq!(app.line.text(), "escape(w^2 - 0.8 + 0.156i, w, z, 100)");
    }

    #[test]
    fn the_wheel_counts_in_the_place_of_the_digit_whose_box_holds_the_pointer() {
        for right_edge in [false, true] {
            let mut app = typing("x + 0.156");
            let index = app.line.text().find('5').expect("the five");
            let view = app.text_field().expect("a field");
            let (from, to) = view.span(index, index + 1);
            let x = if right_edge { to - 1 } else { from + 1 };
            app.pointer_moved(f64::from(x), f64::from(view.area.centre_y()));
            scroll_plain(&mut app, -1.0);
            assert_eq!(app.line.text(), "x + 0.166", "right_edge={right_edge}");
        }
    }

    #[test]
    fn a_family_is_looked_at_where_most_of_its_members_are() {
        let app = typing("family(sum((-1)^k x^(2k+1)/(2k+1)!, k, 0, n), n, 0, 7)");
        assert_eq!(app.analysis.drawing(), Some(Drawing::Family(Var::X)));
        let (_, _, bottom, top) = seen(&app);
        assert!(
            bottom < -1.0 && top > 1.0 && top - bottom < 20.0,
            "sin's own height is in view, not the polynomials' run to infinity: {bottom} to {top}"
        );
    }

    #[test]
    fn a_curve_through_space_turns_with_a_drag_and_comes_closer_with_the_wheel() {
        let mut app = typing("(10(y - x), x(28 - z) - y, xy - 8z/3), (1, 1, 1), 0 <= t <= 10");
        assert_eq!(app.analysis.drawing(), Some(Drawing::Space));
        assert!(app.in_space());
        let fitted = app.orbit;
        let plot = app.space_plot();
        let middle = (f64::from(plot.centre_x()), f64::from(plot.centre_y() + 40));
        app.pointer_moved(middle.0, middle.1);
        let pivot = app.pivot_at(middle);
        let pressed = app.orbit.project(plot, pivot).unwrap();
        app.press();
        app.pointer_moved(middle.0 + 50.0, middle.1 + 20.0);
        assert!(app.orbit.yaw != fitted.yaw, "a drag across turns it round");
        assert!(app.orbit.pitch > fitted.pitch, "a drag down tips it over");
        let turned = app.orbit.project(plot, pivot).unwrap();
        assert!(
            (turned.x - pressed.x).abs() < 1e-6 && (turned.y - pressed.y).abs() < 1e-6,
            "turning keeps what it was pressed over where it was"
        );
        app.release();
        assert!(app.orbit.held.is_none());
        let turned = app.orbit;
        app.press_box();
        app.pointer_moved(middle.0 + 80.0, middle.1 + 20.0);
        app.release_box();
        assert!(app.boxing.is_none());
        assert_ne!(app.orbit.target, turned.target);
        scroll_plain(&mut app, -2.0);
        assert!(
            app.orbit.distance < turned.distance,
            "the wheel up comes closer"
        );
        app.key(Key::View(Command::Fit));
        assert_eq!(app.orbit, fitted);
        app.requested_plot.set(None);
        app.request_plot(1);
        assert!(app.requested_plot.get().is_none());
    }

    #[test]
    fn the_time_slider_runs_a_flow_for_less_of_its_time() {
        let mut app = typing("flow((u, -sin p), (p, u), (x, y), 0.25)");
        assert_eq!(app.analysis.drawing(), Some(Drawing::Phase));
        let slider = app.time_slider().expect("a slider over a flow");
        assert_eq!(app.along, 1.0);
        let quarter = f64::from(slider.rail.x) + f64::from(slider.rail.width) / 4.0;
        let y = f64::from(slider.area.centre_y());
        app.pointer_moved(quarter, y);
        app.press();
        assert!((app.along - 0.25).abs() < 0.05, "{}", app.along);
        assert!(app.along_hold.is_some());
        let plane = app.plot_view();
        app.pointer_moved(quarter + 10_000.0, y);
        assert_eq!(app.along, 1.0, "held past its end, it stands at the end");
        app.pointer_moved(quarter, y);
        app.release();
        assert!(app.along_hold.is_none());
        assert_eq!(
            app.plot_view().at(),
            plane.at(),
            "the plane stayed where it was"
        );
        app.request_plot(1);
        let asked = app.requested_plot.get().expect("a picture asked for");
        let at_quarter = crate::plot::identity(
            app.plot_view(),
            app.analysis_revision,
            1,
            app.backdrop.requested_on_card(),
        )
        .running(app.along);
        assert_eq!(asked.key, at_quarter);
        type_in(&mut app, "x*y");
        assert!(app.time_slider().is_none());
    }

    #[test]
    fn the_play_button_plays_a_flow_through_its_time_and_stops_at_the_end() {
        let mut app = typing("(y, -x, 0), (1, 0, 0), 0 <= t <= 6");
        assert!(app.in_space());
        let button = crate::time_slider::button(app.space_plot()).expect("a play button");
        move_to_centre(&mut app, button);
        assert_eq!(app.hovered(), Some(Target::Play));
        app.press();
        app.release();
        assert!(app.playing.is_some());
        assert_eq!(app.along, 0.0);
        let start = std::time::Instant::now();
        let at = |seconds: f64| start + std::time::Duration::from_secs_f64(seconds);
        app.play(at(0.0), true);
        // A curve through space is always a finished picture, so it moves on
        // even when the frame asked to be refined.
        assert!(app.play(at(0.04), false));
        assert!(app.along > 0.0);
        let mut time = 0.04;
        while app.playing.is_some() {
            time += 0.02;
            app.play(at(time), true);
            assert!(time < 30.0, "it reaches the end");
        }
        assert_eq!(app.along, 1.0);
        app.toggle_play();
        app.play(at(time), true);
        let slider = app.time_slider().expect("a slider");
        click_at(
            &mut app,
            f64::from(slider.rail.x + slider.rail.width / 2),
            f64::from(slider.area.centre_y()),
        );
        assert!(app.playing.is_none());
        // A picture of the plane waits for each picture to be finished.
        let mut plane = typing("flow((u, -sin p), (p, u), (x, y), 0.25)");
        plane.toggle_play();
        plane.play(at(0.0), true);
        let before = plane.along;
        plane.play(at(1.0), false);
        assert_eq!(plane.along, before, "an unfinished picture holds it");
        plane.play(at(1.02), true);
        assert!(plane.along > before);
    }

    #[test]
    fn symbolic_ans_preserves_exact_provenance_across_chains_and_angle_modes() {
        use crate::analysis::Truth;
        use crate::solve::Solution;

        let mut app = typing("sqrt(2)");
        app.key(Key::Enter);
        type_in(&mut app, "ANS^2 = 2");
        assert_eq!(app.analysis.outcome, Outcome::Truth(Truth::True));

        replace_type(&mut app, "1/3");
        app.key(Key::Enter);
        type_in(&mut app, "3 * ANS = 1");
        assert_eq!(app.analysis.outcome, Outcome::Truth(Truth::True));

        replace_type(&mut app, "3x = 1");
        app.key(Key::Enter);
        type_in(&mut app, "3 * ANS = 1");
        assert_eq!(app.analysis.outcome, Outcome::Truth(Truth::True));

        replace_type(&mut app, "pi/2");
        app.key(Key::Enter);
        type_in(&mut app, "cos(x) = sin(x + ANS)");
        assert_eq!(
            app.analysis.outcome,
            Outcome::Solved {
                var: Var::X,
                solution: Solution::EveryDefinedValue,
            }
        );

        press_key(&mut app, Action::Angle);
        assert_eq!(app.angle, Angle::Degrees);
        replace_type(&mut app, "sin(30)");
        app.key(Key::Enter);
        type_in(&mut app, "2 * ANS = 1");
        assert_eq!(app.analysis.outcome, Outcome::Truth(Truth::True));

        press_key(&mut app, Action::Angle);
        assert_eq!(app.angle, Angle::Radians);
        replace_type(&mut app, "2 * ANS = 1");
        assert_eq!(app.analysis.outcome, Outcome::Truth(Truth::True));

        // Repeated ANS chaining stays bounded without blowup.
        replace_type(&mut app, "sqrt(2)");
        app.key(Key::Enter);
        for _ in 0..25 {
            replace_type(&mut app, "ANS + ANS");
            app.key(Key::Enter);
        }
        assert!(app.last_answer.is_some_and(f64::is_finite));

        // S15: arg(-1) in DEG freezes 180 across angle mode switch to RAD.
        press_key(&mut app, Action::Angle);
        assert_eq!(app.angle, Angle::Degrees);
        replace_type(&mut app, "arg(-1)");
        app.key(Key::Enter);
        press_key(&mut app, Action::Angle);
        assert_eq!(app.angle, Angle::Radians);
        replace_type(&mut app, "ANS = 180");
        assert_eq!(app.analysis.outcome, Outcome::Truth(Truth::True));

        // S14: approximate f64 ANS (from x^3 = 2 or rounded 2x = pi) retains f64 tolerance,
        // while exact answers (2+2) stay strict.
        replace_type(&mut app, "x^3 = 2");
        app.key(Key::Enter);
        assert!(!app.last_answer_exact);
        assert!(app.last_answer_expr.is_none());
        replace_type(&mut app, "ANS^3 = 2");
        assert_eq!(app.analysis.outcome, Outcome::Truth(Truth::True));

        replace_type(&mut app, "2*x = pi");
        app.key(Key::Enter);
        assert!(app.last_answer_expr.is_none());
        replace_type(&mut app, "2 * ANS = pi");
        assert_eq!(app.analysis.outcome, Outcome::Truth(Truth::True));

        replace_type(&mut app, "2 + 2");
        app.key(Key::Enter);
        assert!(app.last_answer_exact);
        replace_type(&mut app, "ANS = 4 + 1e-13");
        assert_eq!(app.analysis.outcome, Outcome::Truth(Truth::False));

        // S20: symbolic_answer is precomputed on Analysis (worker thread), not recomputed in record().
        replace_type(&mut app, "1/3");
        assert!(app.analysis.symbolic_answer.is_some());
        assert!(app.analysis.answer_is_exact);

        // Iter-2 S2: 20-digit integer ANS retains exact value across Enter.
        replace_type(&mut app, "18446744073709551616");
        app.key(Key::Enter);
        replace_type(&mut app, "ANS = 2^64");
        assert_eq!(app.analysis.outcome, Outcome::Truth(Truth::True));
    }
}
