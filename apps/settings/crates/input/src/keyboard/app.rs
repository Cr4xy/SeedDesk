//! Pure model state and input logic (no drawing or Wayland I/O).
//! The only ground-truth state not derived from requests is crate::keyboard::keymap::Live from the
//! compositor's keymap.

use super::work::{Job as WorkJob, Lane};
use crate::localization::{text as t, Failure};
use seeddesk_app_drawing::text::Text;
use seeddesk_app_drawing::widget_source;
use seeddesk_app_storage::owned_work::{Completion, WorkerReply};
use seeddesk_app_ui::ButtonState;
use seeddesk_app_widgets::field::{Field, Outcome};
use seeddesk_app_widgets::scroll_view::ScrollView;
use seeddesk_app_widgets::split_pane::{Kept, Orientation, SplitPane};
use seeddesk_app_widgets::status_line::Status;
use seeddesk_ui::TextFieldModifiers;

use crate::keyboard::keymap::{self, Live, MAX_GROUPS};
use crate::keyboard::layout;
use crate::keyboard::registry::{self, Choice, KeyOption};
use crate::keyboard::service::{self, Answer, Settings};
use crate::keyboard::widget::WidgetSource;

pub const IN_USE_ACTION: WidgetSource = widget_source!(Action);
pub const CATALOGUE_ACTION: WidgetSource = widget_source!(Action);
pub const SWITCH_ACTION: WidgetSource = widget_source!(Action);
pub const COMPOSE_ACTION: WidgetSource = widget_source!(Action);
pub const RESET_ACTION: WidgetSource = widget_source!(Action);
pub const INPUT_METHOD_ACTION: WidgetSource = widget_source!(Action);
pub const MEMORY_ACTION: WidgetSource = widget_source!(Action);
pub const SCROLL_ACTION: WidgetSource = widget_source!(Action);
pub const SEARCH_EDIT: WidgetSource = widget_source!(Action);
pub const STATUS_DEFINITION: WidgetSource = widget_source!(Definition);

pub const INPUT_METHOD_ENGINE: &str = "fcitx5";
const INPUT_METHOD_NAME: &str = "Fcitx5";

/// The rules and model every keyboard is built on. They are the desktop's, and
/// this window never changes them; they are named here so that a keyboard can
/// be compiled before anybody is asked to type on it.
const RULES: &str = "evdev";
const MODEL: &str = "pc105";

pub use seeddesk_control_ui::form::Key;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// One answer of what Super+Escape does, by its place in
    /// [`crate::keyboard::shutdown_shortcut::Choice::ALL`].
    SuperEscape(usize),
    ShortcutScrollbar,
    /// The scrollbar of the groups beside the shortcuts.
    FilterScrollbar,
    /// One button for the chosen row: its place in the page's rows, and the
    /// operation's place in what that row offers.
    ShortcutAction(usize, usize),
    ShortcutRow(usize),
    ShortcutFilter(usize),
    ShortcutSearch,
    ShortcutRefresh,
    AddCommand,
    CommandField(super::command_editor::Part),
    CommandTerminal,
    CommandSave,
    CommandCancel,
    /// One of the layouts in use: pressing it types in that one from now on.
    InUse(usize),
    Remove(usize),
    Switch,
    Compose,
    Reset,
    InputMethod,
    LayoutMemory(super::layout_memory::Mode),
    Catalogue(usize),
    Search,
    Scrollbar,
    InUseScrollbar,
    FindCharacter,
    CharacterClose,
    CharacterSearch,
    CharacterScrollbar,
    /// One character in the results, by the character itself rather than by
    /// its place in a list that a later answer may replace.
    CharacterRow(super::characters::Scalar),
    /// Copy of the character under review when the press began.
    CharacterCopy(super::characters::Scalar),
    /// First page, Next page or Try again under the results, by their place
    /// in [`super::character_view::FIRST_PAGE`] and its neighbours.
    CharacterPage(usize),
    RetryLayoutMemory,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum View {
    #[default]
    Layouts,
    DesktopShortcuts,
    AppShortcuts,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InUse {
    pub layout: String,
    pub variant: String,
    /// What to call it: the machine's own name for it, or its code when the
    /// machine's catalogue has nothing by that name.
    pub name: String,
}

/// Which layout one row is about, independently of its place in a list that
/// a later answer may rearrange.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayoutId {
    pub layout: String,
    pub variant: String,
}

impl InUse {
    #[must_use]
    pub fn id(&self) -> LayoutId {
        LayoutId {
            layout: self.layout.clone(),
            variant: self.variant.clone(),
        }
    }

    fn is(&self, id: &LayoutId) -> bool {
        self.layout == id.layout && self.variant == id.variant
    }

    #[must_use]
    pub fn code(&self) -> String {
        if self.variant.is_empty() {
            self.layout.clone()
        } else {
            format!("{}({})", self.layout, self.variant)
        }
    }
}

/// One change somebody asked for, by what it is about rather than as a whole
/// list of layouts: another window may change the keyboard before this one is
/// made, and a change to one layout must not undo that.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Edit {
    /// Type on this layout from now on, adding it when it is not in use.
    Add(InUse),
    Remove(LayoutId),
    MakeFirst(LayoutId),
    Switch(String),
    Compose(String),
    Reset,
}

impl Edit {
    fn about(&self) -> Option<&LayoutId> {
        match self {
            Self::Remove(id) | Self::MakeFirst(id) => Some(id),
            Self::Add(_) | Self::Switch(_) | Self::Compose(_) | Self::Reset => None,
        }
    }

    /// Whether this change, made after `older`, leaves nothing of `older`
    /// standing, so that `older` need not be kept.
    fn replaces(&self, older: &Self) -> bool {
        match (self, older) {
            (Self::Reset, _) => true,
            (Self::Switch(_), Self::Switch(_)) | (Self::Compose(_), Self::Compose(_)) => true,
            // Adding a layout takes it off wherever it was and puts it first;
            // taking it off leaves it nowhere. Either way nothing earlier said
            // about that layout matters any more.
            (Self::Add(layout), older) => {
                older.about().is_some_and(|id| layout.is(id))
                    || matches!(older, Self::Add(other) if other.id() == layout.id())
            }
            (Self::Remove(id), older) => {
                older.about() == Some(id) || matches!(older, Self::Add(other) if other.is(id))
            }
            (Self::MakeFirst(id), Self::MakeFirst(other)) => id == other,
            _ => false,
        }
    }
}

#[derive(Clone, Debug)]
struct Pending {
    /// Later changes have larger numbers; a request names the last one it
    /// carries.
    seq: u64,
    edit: Edit,
}

/// The keyboard one answer becomes once the changes asked for are made.
#[derive(Clone, Debug, Default)]
struct Projection {
    layouts: Vec<InUse>,
    options: String,
    chosen: bool,
    /// Additions that would make a fifth layout, by their number.
    refused: Vec<u64>,
}

/// A press on a row of layouts in use, by the layout rather than the row.
#[derive(Clone, Debug, PartialEq, Eq)]
struct LayoutPress {
    id: LayoutId,
    remove: bool,
}

const LAYOUTS: &str = "layouts";
const INPUT_METHOD: &str = "input-method";

#[derive(Clone, Debug)]
enum Job {
    Query,
    /// One keyboard, built from every change still asked for on top of the
    /// answer named `expected`, through change number `through`.
    Set {
        expected: Box<service::Declaration>,
        layouts: Vec<InUse>,
        layout: String,
        variant: String,
        options: String,
        through: u64,
    },
    Reset {
        through: u64,
    },
    InputMethod(Option<String>),
}
impl WorkJob for Job {
    type Answer = Result<Answer, Failure>;
    fn control(&self) -> String {
        match self {
            Self::Query => "query",
            Self::InputMethod(_) => INPUT_METHOD,
            _ => LAYOUTS,
        }
        .into()
    }
    fn run(self) -> Self::Answer {
        match self {
            Self::Query => service::query().map(Answer::Keyboard),
            Self::Reset { .. } => service::reset().map(Answer::Keyboard),
            Self::InputMethod(engine) => {
                service::set_input_method(engine.as_deref()).map(Answer::Keyboard)
            }
            Self::Set {
                expected,
                layouts,
                layout,
                variant,
                options,
                ..
            } => {
                if !keymap::compiles(RULES, MODEL, &layout, &variant, &options) {
                    return Err(Failure::context(
                        "keyboard-build-heading",
                        Failure::External(
                            layouts
                                .iter()
                                .map(|entry| entry.name.as_str())
                                .collect::<Vec<_>>()
                                .join(", "),
                        ),
                    ));
                }
                service::set_if_current(expected.as_ref(), &layout, &variant, &options)
            }
        }
    }
}

pub struct App {
    /// Which tab this window is; it never changes.
    pub view: View,
    pub characters: super::characters::Model,
    pub character_view: super::character_view::View,
    work: Lane<Job>,
    /// What the desktop last said it has.
    confirmed: Option<Settings>,
    /// The changes asked for here and not yet confirmed, oldest first.
    edits: Vec<Pending>,
    next_edit: u64,
    /// Changes the desktop refused or could not be asked for, kept for the
    /// close question to send again or let go.
    failed_edits: Vec<Edit>,
    /// The input method asked for while that request is on its way.
    input_method_intent: Option<Option<String>>,
    failed_input_method: Option<Option<String>>,
    /// The layouts the desktop will have once every change asked for here is
    /// made: what a press on a row is carried out against.
    projected: Vec<InUse>,
    /// Answers and rollbacks wait here while somebody points at or holds a
    /// row, so that a row never changes under a press.
    rows: seeddesk_ui::stable_list::StableList<Vec<InUse>, LayoutPress>,
    /// The keymap the compositor last handed over, to tell a new one apart.
    keymap_seen: Option<u64>,
    /// The independent live-window layout preference and its owned worker.
    pub layout_memory: super::layout_memory::Model,
    pub shortcuts: crate::keyboard::shortcuts::Page,
    pub super_escape: crate::keyboard::shutdown_shortcut::Section,
    pub text: Text,
    pub width: i32,
    pub height: i32,

    pub catalogue: Vec<Choice>,
    pub switches: Vec<KeyOption>,
    pub compose_keys: Vec<KeyOption>,

    pub search: Field,
    pub matches: Vec<usize>,
    applied_query: String,
    catalogue_queries: seeddesk_ui::stable_list::StableList<String>,
    /// The row of the catalogue the arrows are on.
    pub selected: usize,
    /// How far the catalogue is scrolled, in rows: the first row drawn. Its
    /// scrollbar's thumb while the pointer holds it.
    pub scroll: ScrollView,
    /// How far the column of layouts in use is scrolled, in pixels.
    pub in_use_scroll: ScrollView,
    pub in_use_split: SplitPane,

    /// The layouts the window shows, first one first: what the desktop is
    /// set up with and the changes asked for here, held still while somebody
    /// points at or presses one of them.
    pub in_use: Vec<InUse>,
    pub options: String,
    /// Whether the keyboard is one somebody chose, rather than the desktop's
    /// own.
    pub chosen: bool,
    pub input_method: Option<String>,
    pub input_method_installed: bool,

    pub live: Live,

    /// What the window says along the bottom: the last thing that happened,
    /// quietly, or what went wrong, standing until something else happens.
    pub message: Status,
    pub hover: Option<Target>,
    pub pressed: Option<Target>,
    pressed_shortcut: Option<(String, String, usize)>,
    /// Whether this window holds the keyboard, which is what the caret in the
    /// search box follows. There is one place to type here, so the window
    /// having the keys and the field having them are the same thing.
    pub searching: bool,
}

impl App {
    pub fn appearance_changed(&mut self) {
        self.message
            .refresh_language()
            .expect("validated Settings status message");
        self.pointer_left();
        self.resized(self.width, self.height);
    }

    #[must_use]
    pub fn new(text: Text) -> Self {
        Self::new_with_work(text, Lane::default())
    }

    /// The window of one of the Keyboard page's tabs. A shortcut tab reads
    /// neither this machine's layouts nor the desktop's keyboard: it has no
    /// use for them.
    pub fn for_view(text: Text, view: View) -> Self {
        if view == View::Layouts {
            return Self::new(text);
        }
        let mut app = Self::blank(text, Lane::default(), view);
        app.shortcuts.open = true;
        app.shortcuts.desktop = view == View::DesktopShortcuts;
        app.searching = true;
        app
    }

    fn say_owned(
        &mut self,
        key: &'static str,
        args: &[(&str, &str)],
        tone: seeddesk_app_widgets::status_line::Tone,
    ) {
        self.message
            .say_owned(crate::localization::owned(key, args), tone)
            .expect("validated Settings status message");
    }

    fn say_quiet(&mut self, key: &'static str) {
        self.say_owned(key, &[], seeddesk_app_widgets::status_line::Tone::Quiet);
    }

    fn say_trouble(&mut self, key: &'static str, args: &[(&str, &str)]) {
        self.say_owned(key, args, seeddesk_app_widgets::status_line::Tone::Trouble);
    }

    fn new_with_work(text: Text, work: Lane<Job>) -> Self {
        let mut app = Self::blank(text, work, View::Layouts);
        registry::Registry {
            choices: app.catalogue,
            switches: app.switches,
            compose_keys: app.compose_keys,
        } = registry::read();
        app.refilter();
        if app.catalogue.is_empty() {
            app.say_trouble("This machine's list of keyboard layouts could not be read, so there is nothing to choose from. Install the X11 keyboard layout data, then reopen Keyboard Control.", &[]);
        }
        app.work.submit(Job::Query);
        app.layout_memory.refresh();
        app.poll();
        app
    }

    fn blank(text: Text, work: Lane<Job>, view: View) -> Self {
        let catalogue = Vec::new();
        let switches = Vec::new();
        let compose_keys = Vec::new();
        Self {
            view,
            work,
            confirmed: None,
            edits: Vec::new(),
            next_edit: 0,
            failed_edits: Vec::new(),
            input_method_intent: None,
            failed_input_method: None,
            projected: Vec::new(),
            rows: seeddesk_ui::stable_list::StableList::default(),
            keymap_seen: None,
            layout_memory: super::layout_memory::Model::default(),
            characters: super::characters::Model::default(),
            character_view: super::character_view::View::default(),
            text,
            width: crate::keyboard::theme::INITIAL_WIDTH,
            height: crate::keyboard::theme::INITIAL_HEIGHT,
            catalogue,
            switches,
            compose_keys,
            search: Field::new(""),
            shortcuts: crate::keyboard::shortcuts::Page::default(),
            super_escape: crate::keyboard::shutdown_shortcut::Section::default(),
            matches: Vec::new(),
            applied_query: String::new(),
            catalogue_queries: seeddesk_ui::stable_list::StableList::press_only(),
            selected: 0,
            scroll: ScrollView::new(),
            in_use_scroll: ScrollView::new(),
            in_use_split: SplitPane::new(
                "keyboard",
                Orientation::SideBySide,
                Kept::First,
                crate::keyboard::theme::in_use_sizes,
            ),
            in_use: Vec::new(),
            options: String::new(),
            chosen: false,
            input_method: None,
            input_method_installed: view == View::Layouts && input_method_installed(),
            live: Live::default(),
            message: Status::new(),
            hover: None,
            pressed: None,
            pressed_shortcut: None,
            searching: true,
        }
    }

    pub fn resized(&mut self, width: i32, height: i32) {
        self.width = width.max(1);
        self.height = height.max(1);
        self.settle_scroll();
    }

    /// The keyboard the last answer becomes once every change still asked
    /// for here is made, in the order it was asked for.
    fn projection(&self) -> Projection {
        let Some(base) = &self.confirmed else {
            return Projection::default();
        };
        let mut projection = Projection {
            layouts: self.layouts_of(&base.layout, &base.variant),
            options: base.options.clone(),
            chosen: base.chosen,
            refused: Vec::new(),
        };
        for pending in &self.edits {
            let layouts = &mut projection.layouts;
            match &pending.edit {
                Edit::Add(layout) => {
                    layouts.retain(|other| other.id() != layout.id());
                    if layouts.len() >= MAX_GROUPS {
                        projection.refused.push(pending.seq);
                        continue;
                    }
                    layouts.insert(0, layout.clone());
                }
                Edit::Remove(id) => match layouts.iter().position(|layout| layout.is(id)) {
                    Some(at) if layouts.len() > 1 => {
                        layouts.remove(at);
                    }
                    _ => continue,
                },
                Edit::MakeFirst(id) => match layouts.iter().position(|layout| layout.is(id)) {
                    Some(at) if at > 0 => {
                        let first = layouts.remove(at);
                        layouts.insert(0, first);
                    }
                    _ => continue,
                },
                Edit::Switch(switch) => {
                    projection.options = options_with(&projection.options, "grp:", switch);
                }
                Edit::Compose(compose) => {
                    projection.options = options_with(&projection.options, "compose:", compose);
                }
                Edit::Reset => {
                    projection.layouts =
                        self.layouts_of(&base.default_layout, &base.default_variant);
                    projection.options.clone_from(&base.default_options);
                    projection.chosen = false;
                    continue;
                }
            }
            projection.chosen = true;
        }
        projection
    }

    /// Work out again what the window shows. A change the person just asked
    /// for is shown at once; anything else waits while a row is pointed at
    /// or held.
    fn project(&mut self, asked_here: bool) {
        let projection = self.projection();
        self.options = projection.options;
        self.chosen = projection.chosen;
        self.input_method = match &self.input_method_intent {
            Some(intent) => intent.clone(),
            None => self
                .confirmed
                .as_ref()
                .and_then(|settings| settings.input_method.clone()),
        };
        self.projected.clone_from(&projection.layouts);
        if asked_here {
            self.rows.discard_pending();
            self.in_use = projection.layouts;
        } else if let Some(rows) = self.rows.offer(projection.layouts) {
            self.in_use = rows;
        }
    }

    fn layouts_in_flight(&self) -> Option<u64> {
        match self.work.active.as_ref()? {
            Job::Set { through, .. } | Job::Reset { through } => Some(*through),
            Job::Query | Job::InputMethod(_) => None,
        }
    }

    /// Bring the one waiting layouts request in step with the latest answer
    /// and every change still asked for. A request already sent is answered
    /// first; whatever it did not carry follows it, built on that answer.
    fn schedule_layouts(&mut self) {
        let Some(base) = self.confirmed.clone() else {
            return;
        };
        let projection = self.projection();
        if !projection.refused.is_empty() {
            // Another window filled the keyboard meanwhile. Only the layout
            // that no longer fits is refused; everything else stands.
            self.edits
                .retain(|pending| !projection.refused.contains(&pending.seq));
            self.say_trouble("keyboard-limit", &[("maximum", &MAX_GROUPS.to_string())]);
            self.schedule_layouts();
            return;
        }
        let job = self.next_layouts_job(&base, projection);
        // The waiting request is replaced where it stands, so rebuilding it
        // never puts it behind work asked for after it.
        let waiting = self
            .work
            .queued
            .iter()
            .position(|job| job.control() == LAYOUTS);
        match (waiting, job) {
            (Some(at), Some(job)) => self.work.queued[at] = job,
            (Some(at), None) => {
                self.work.queued.remove(at);
            }
            (None, Some(job)) => self.work.submit(job),
            (None, None) => {}
        }
    }

    fn next_layouts_job(&mut self, base: &Settings, projection: Projection) -> Option<Job> {
        let in_flight = self.layouts_in_flight();
        let first = self.edits.first()?;
        let last = self.edits.last()?.seq;
        if in_flight.is_some_and(|through| through >= last) {
            return None;
        }
        if first.edit == Edit::Reset && in_flight.is_none_or(|through| through < first.seq) {
            return Some(Job::Reset { through: first.seq });
        }
        let unchanged = projection.layouts == self.layouts_of(&base.layout, &base.variant)
            && projection.options == base.options
            && projection.chosen == base.chosen;
        if unchanged && in_flight.is_none() {
            self.edits.clear();
            return None;
        }
        let layout = projection
            .layouts
            .iter()
            .map(|entry| entry.layout.as_str())
            .collect::<Vec<_>>()
            .join(",");
        let variants = projection
            .layouts
            .iter()
            .map(|entry| entry.variant.as_str())
            .collect::<Vec<_>>();
        let variant = if variants.iter().all(|variant| variant.is_empty()) {
            String::new()
        } else {
            variants.join(",")
        };
        Some(Job::Set {
            expected: Box::new(base.declaration()),
            layouts: projection.layouts,
            layout,
            variant,
            options: projection.options,
            through: last,
        })
    }

    /// Ask for one change to the layouts, keeping every other change asked
    /// for here and whatever another window changed meanwhile.
    fn ask(&mut self, edit: Edit) {
        if self.confirmed.is_none() {
            return;
        }
        self.edits.retain(|older| !edit.replaces(&older.edit));
        // The person has seen what was refused, and asked for something
        // else since.
        self.failed_edits.clear();
        let words = if edit == Edit::Reset {
            "Restoring the desktop's keyboard…"
        } else {
            "Changing keyboard layouts…"
        };
        self.next_edit += 1;
        self.edits.push(Pending {
            seq: self.next_edit,
            edit,
        });
        self.say_quiet(words);
        self.schedule_layouts();
        self.project(true);
        self.poll();
    }

    pub fn saving(&self) -> bool {
        !self.edits.is_empty()
            || self.input_method_intent.is_some()
            || self.layout_memory.requested.is_some()
            || self.super_escape.saving()
    }

    /// Whether a change asked for here was refused or never reached the
    /// desktop, and has been neither asked for again nor let go.
    pub fn has_unsaved(&self) -> bool {
        !self.failed_edits.is_empty()
            || self.failed_input_method.is_some()
            || self.super_escape.unsaved()
    }

    pub fn retry_failed(&mut self) {
        if self.edits.is_empty() && self.confirmed.is_some() && !self.failed_edits.is_empty() {
            for edit in std::mem::take(&mut self.failed_edits) {
                self.next_edit += 1;
                self.edits.push(Pending {
                    seq: self.next_edit,
                    edit,
                });
            }
            self.say_quiet("Changing keyboard layouts…");
            self.schedule_layouts();
        }
        if self.input_method_intent.is_none() {
            if let Some(engine) = self.failed_input_method.take() {
                self.input_method_intent = Some(engine.clone());
                self.work.submit(Job::InputMethod(engine));
            }
        }
        self.project(true);
        self.super_escape.retry();
        self.poll();
    }

    pub fn discard_failed(&mut self) {
        self.failed_edits.clear();
        self.failed_input_method = None;
        self.super_escape.discard();
    }

    /// Whether the layout one row shows is still one the keyboard will
    /// have, so that a press on it can mean something.
    #[must_use]
    pub fn in_use_available(&self, at: usize) -> bool {
        self.in_use
            .get(at)
            .is_some_and(|row| self.projected.iter().any(|layout| layout.id() == row.id()))
    }

    #[must_use]
    pub fn in_use_removable(&self, at: usize) -> bool {
        self.in_use_available(at) && self.projected.len() > 1
    }

    /// Whether a point is over the rows of layouts in use, where an answer
    /// would move a row under the pointer.
    fn over_rows(&self, x: f64, y: f64) -> bool {
        if self.shortcuts.open || self.characters.is_open() {
            return false;
        }
        let column = layout::compute(self).in_use;
        let rows = column.rows;
        let (Some(first), Some(last)) = (rows.first(), rows.last()) else {
            return false;
        };
        crate::keyboard::geom::Rect::new(
            first.area.x,
            first.area.y,
            first.area.width,
            last.area.bottom() - first.area.y,
        )
        .intersect(column.viewport)
        .holds(x, y)
    }

    /// Returns the input method button label and enabled state; without an engine installed, shows
    /// what to install instead of a dead button.
    #[must_use]
    pub fn input_method_button(&self) -> (String, bool) {
        if self.input_method.is_some() {
            (
                crate::localization::message("input-method-stop", &[("method", INPUT_METHOD_NAME)]),
                true,
            )
        } else if self.input_method_installed {
            (
                crate::localization::message("input-method-use", &[("method", INPUT_METHOD_NAME)]),
                true,
            )
        } else {
            (
                crate::localization::message(
                    "input-method-install",
                    &[("method", INPUT_METHOD_NAME)],
                ),
                false,
            )
        }
    }

    /// Parses paired XKB layout and variant lists; if variants stops early, trailing layouts get no
    /// variant.
    pub(crate) fn layouts_of(&self, layouts: &str, variants: &str) -> Vec<InUse> {
        if layouts.is_empty() {
            return Vec::new();
        }
        let mut variants = variants.split(',');
        layouts
            .split(',')
            .take(MAX_GROUPS)
            .map(|layout| {
                let variant = variants.next().unwrap_or_default();
                InUse {
                    layout: layout.to_owned(),
                    variant: variant.to_owned(),
                    name: self.name_of(layout, variant),
                }
            })
            .collect()
    }

    fn name_of(&self, layout: &str, variant: &str) -> String {
        self.catalogue
            .iter()
            .find(|choice| choice.layout == layout && choice.variant == variant)
            .map_or_else(
                || {
                    if variant.is_empty() {
                        layout.to_owned()
                    } else {
                        format!("{layout}({variant})")
                    }
                },
                |choice| choice.name.clone(),
            )
    }

    fn option_with(&self, prefix: &str) -> &str {
        self.options
            .split(',')
            .find(|option| option.starts_with(prefix))
            .unwrap_or_default()
    }

    fn option_name<'a>(value: &'a str, offered: &'a [KeyOption]) -> &'a str {
        if value.is_empty() {
            return t("Nothing");
        }
        offered
            .iter()
            .find(|entry| entry.option == value)
            .map_or(value, |entry| entry.name.as_str())
    }

    #[must_use]
    pub fn switch(&self) -> &str {
        self.option_with("grp:")
    }

    #[must_use]
    pub fn switch_name(&self) -> &str {
        Self::option_name(self.switch(), &self.switches)
    }

    #[must_use]
    pub fn compose(&self) -> &str {
        self.option_with("compose:")
    }

    #[must_use]
    pub fn compose_name(&self) -> &str {
        Self::option_name(self.compose(), &self.compose_keys)
    }

    /// Returns the active typing layout from the compositor keymap, falling back to desktop
    /// settings before focus or a seat keyboard arrives.
    #[must_use]
    pub fn typing_now(&self) -> Option<&str> {
        self.live
            .typing_now()
            .or_else(|| self.in_use.first().map(|layout| layout.name.as_str()))
    }

    /// Handles a new compositor keymap and re-queries desktop settings, because options can change
    /// even when layout names stay identical.
    pub fn keymap_changed(&mut self, keymap: &str) -> bool {
        let seen = {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            keymap.hash(&mut hasher);
            hasher.finish()
        };
        if self
            .keymap_seen
            .replace(seen)
            .is_none_or(|before| before != seen)
        {
            self.work.submit(Job::Query);
        }
        let read = keymap::read(keymap);
        self.live.right_alt_is_altgr = read.right_alt_is_altgr;
        if read.groups == self.live.groups {
            return false;
        }
        self.live.groups = read.groups;
        self.live.active = self
            .live
            .active
            .min(self.live.groups.len().saturating_sub(1));
        true
    }

    pub fn group_changed(&mut self, group: u32) -> bool {
        let group = usize::try_from(group).unwrap_or(0);
        if group == self.live.active {
            return false;
        }
        self.live.active = group;
        true
    }

    pub fn typing_here(&mut self, here: bool) -> bool {
        if self.searching == here {
            return false;
        }
        self.searching = here;
        true
    }

    pub fn keyboard_left(&mut self) -> bool {
        let typed_here = std::mem::take(&mut self.searching);
        std::mem::take(&mut self.live) != Live::default() || typed_here
    }

    /// Empty search keeps XKB base-then-variants browse order; non-empty search ranks all base
    /// layouts before variants (via seeddesk_app_ui::search) so country layouts are not buried
    /// under other layouts' variants.
    fn refilter(&mut self) {
        if let Some(query) = self.catalogue_queries.offer(self.search.text().to_owned()) {
            self.apply_filter(query);
        }
    }
    fn apply_filter(&mut self, query: String) {
        if self.applied_query != query {
            self.selected = 0;
            self.scroll.reset();
        }
        self.applied_query = query;
        let search = seeddesk_app_ui::search::Query::new(&self.applied_query);
        let mut ranked: Vec<_> = self
            .catalogue
            .iter()
            .enumerate()
            .filter_map(|(index, choice)| Some((search.rank_any(choice.searched_by())?, index)))
            .collect();
        if !search.is_empty() {
            ranked.sort_by(|(left, at), (right, other)| {
                let variant = |index: usize| !self.catalogue[index].variant.is_empty();
                (variant(*at), std::cmp::Reverse(*left))
                    .cmp(&(variant(*other), std::cmp::Reverse(*right)))
            });
        }
        self.matches = ranked.into_iter().map(|(_, index)| index).collect();
        self.selected = self.selected.min(self.matches.len().saturating_sub(1));
        self.settle_scroll();
    }

    #[must_use]
    pub fn visible_rows(&self) -> usize {
        let layout = layout::compute(self);
        layout.catalogue.visible_rows()
    }

    fn settle_scroll(&mut self) {
        let extent = layout::compute(self).catalogue.extent;
        self.scroll.reveal(self.selected, 1, extent);
    }

    fn select(&mut self, rows: isize) -> bool {
        if self.matches.is_empty() {
            return false;
        }
        let last = self.matches.len() - 1;
        let moved = self
            .selected
            .saturating_add_signed(rows.clamp(-(last as isize + 1), last as isize + 1))
            .min(last);
        if moved == self.selected {
            return false;
        }
        self.selected = moved;
        self.settle_scroll();
        true
    }

    /// Scrolls the view without moving selection; positive rows scrolls down (wheel turned away),
    /// matching other windows.
    pub fn scroll_by(&mut self, rows: isize) -> bool {
        if self.characters.is_open() {
            let extent = super::character_view::compute(self).extent;
            return self.character_view.scroll.scroll_by(rows, extent);
        }
        if self.shortcuts.open {
            let extent = crate::keyboard::shortcuts::extent(self);
            return self.shortcuts.scroll.scroll_by(
                rows.saturating_mul(seeddesk_ui::appearance::metric(24) as isize),
                extent,
            );
        }
        let extent = layout::compute(self).catalogue.extent;
        self.scroll.scroll_by(rows, extent)
    }

    /// Scrolls what stands under the pointer: the layouts in use or the groups of shortcuts when
    /// it is over them, and the long list beside them anywhere else.
    pub fn scroll_at(&mut self, x: f64, y: f64, rows: isize) -> bool {
        let pixels = rows.saturating_mul(seeddesk_ui::appearance::metric(24) as isize);
        let moved = if self.shortcuts.open {
            let groups = crate::keyboard::shortcuts::layout(self);
            if self.shortcuts.editor.is_some() || !groups.filters.holds(x, y) {
                return self.scroll_by(rows);
            }
            self.shortcuts
                .filter_scroll
                .scroll_by(pixels, groups.filter_extent)
        } else {
            let column = layout::compute(self).in_use;
            if self.characters.is_open() || !column.area.holds(x, y) {
                return self.scroll_by(rows);
            }
            self.in_use_scroll.scroll_by(pixels, column.extent)
        };
        // Something else is under the pointer now, and a press held on what left is over.
        if moved {
            self.rows.release();
            self.pressed = None;
            self.pressed_shortcut = None;
            self.pointer_moved(x, y);
        }
        moved
    }

    /// Show the group of shortcuts just chosen for the person, wherever the rail is scrolled to.
    pub fn reveal_filter(&mut self) -> bool {
        if !std::mem::take(&mut self.shortcuts.filter_chosen) {
            return false;
        }
        let groups = crate::keyboard::shortcuts::layout(self);
        let Some((top, height)) = crate::keyboard::shortcuts::filter_top(self) else {
            return false;
        };
        self.shortcuts
            .filter_scroll
            .reveal(top, height, groups.filter_extent)
    }

    pub fn target(&self, x: f64, y: f64) -> Option<Target> {
        // Nothing behind an open question can be pressed.
        if let Some(editor) = self
            .shortcuts
            .editor
            .as_ref()
            .filter(|_| self.shortcuts.open)
        {
            return super::command_editor::target(self, editor, x, y);
        }
        if self.shortcuts.open {
            crate::keyboard::shortcuts::target(self, x, y)
        } else if self.characters.is_open() {
            super::character_view::target(self, x, y)
        } else {
            layout::compute(self).target(x, y)
        }
    }

    pub fn pointer_moved(&mut self, x: f64, y: f64) -> bool {
        if self.shortcuts.open && self.shortcuts.scroll.held() {
            let layout = crate::keyboard::shortcuts::layout(self);
            return self.shortcuts.scroll.drag(
                layout.bar,
                x,
                y,
                crate::keyboard::shortcuts::extent(self),
            );
        }
        if self.shortcuts.open && self.shortcuts.filter_scroll.held() {
            let groups = crate::keyboard::shortcuts::layout(self);
            return self.shortcuts.filter_scroll.drag(
                groups.filter_bar,
                x,
                y,
                groups.filter_extent,
            );
        }
        if self.in_use_scroll.held() {
            let column = layout::compute(self).in_use;
            return self.in_use_scroll.drag(column.bar, x, y, column.extent);
        }
        if self.character_view.scroll.held() {
            let view = super::character_view::compute(self);
            return self.character_view.scroll.drag(view.bar, x, y, view.extent);
        }
        if self.scroll.held() {
            let catalogue = layout::compute(self).catalogue;
            return self.scroll.drag(catalogue.bar, x, y, catalogue.extent);
        }
        let over = self.over_rows(x, y);
        let mut changed = false;
        if let Some(rows) = self.rows.pointer(over) {
            self.in_use = rows;
            changed = true;
        }
        let hover = self.target(x, y);
        if hover == self.hover {
            return changed;
        }
        self.hover = hover;
        true
    }

    pub fn pointer_left(&mut self) -> bool {
        self.rows.release();
        let rows = self.rows.pointer(false);
        let moved = rows.is_some();
        if let Some(rows) = rows {
            self.in_use = rows;
        }
        if self.hover.is_none()
            && self.pressed.is_none()
            && self.pressed_shortcut.is_none()
            && !self.catalogue_queries.protected()
        {
            return moved;
        }
        self.hover = None;
        self.shortcuts.scroll.release();
        self.shortcuts.filter_scroll.release();
        self.in_use_scroll.release();
        self.cancel_catalogue_press();
        self.pressed = None;
        self.pressed_shortcut = None;
        self.scroll.release();
        self.character_view.scroll.release();
        true
    }

    pub fn cancel_catalogue_press(&mut self) -> bool {
        let held = self.catalogue_queries.protected();
        self.catalogue_queries.release();
        if held {
            self.pressed = None;
            self.scroll.release();
        }
        if let Some(query) = self.catalogue_queries.take_ready() {
            self.apply_filter(query);
        }
        held
    }

    pub fn press(&mut self, x: f64, y: f64) -> bool {
        let layout = layout::compute(self);
        if !self.characters.is_open() && layout.catalogue.panel.holds(x, y) {
            self.catalogue_queries.press(());
        }
        self.pressed = self.target(x, y);
        if let Some(Target::InUse(at) | Target::Remove(at)) = self.pressed {
            if let Some(row) = self.in_use.get(at) {
                self.rows.press(LayoutPress {
                    id: row.id(),
                    remove: matches!(self.pressed, Some(Target::Remove(_))),
                });
            }
        }
        self.pressed_shortcut = match self.pressed {
            Some(Target::ShortcutAction(index, operation)) => self
                .shortcuts
                .rows
                .get(index)
                .map(|row| (row.application.clone(), row.id.clone(), operation)),
            _ => None,
        };
        if self.pressed == Some(Target::ShortcutScrollbar) {
            let shortcuts = crate::keyboard::shortcuts::layout(self);
            self.shortcuts.scroll.press(
                shortcuts.bar,
                x,
                y,
                crate::keyboard::shortcuts::extent(self),
            );
        }
        if self.pressed == Some(Target::FilterScrollbar) {
            let groups = crate::keyboard::shortcuts::layout(self);
            self.shortcuts
                .filter_scroll
                .press(groups.filter_bar, x, y, groups.filter_extent);
        }
        if self.pressed == Some(Target::InUseScrollbar) {
            let column = &layout.in_use;
            self.in_use_scroll.press(column.bar, x, y, column.extent);
        }
        if self.pressed == Some(Target::CharacterScrollbar) {
            let view = super::character_view::compute(self);
            self.character_view
                .scroll
                .press(view.bar, x, y, view.extent);
        }
        if self.pressed == Some(Target::CharacterSearch) {
            self.searching = true;
        }
        if self.pressed == Some(Target::ShortcutSearch) {
            self.searching = true;
            let area_x = crate::keyboard::shortcuts::layout(self).search_text.x;
            place_caret(&self.text, &mut self.shortcuts.query, area_x, x);
        }
        if self.pressed == Some(Target::Scrollbar) {
            let catalogue = &layout.catalogue;
            self.scroll.press(catalogue.bar, x, y, catalogue.extent);
        }
        if let Some(Target::Search) = self.pressed {
            self.searching = true;
            place_caret(
                &self.text,
                &mut self.search,
                layout.catalogue.search_text.x,
                x,
            );
        }
        self.pressed.is_some()
    }

    pub fn release(&mut self, x: f64, y: f64) -> bool {
        let changed = self.scroll.release()
            | self.character_view.scroll.release()
            | self.shortcuts.scroll.release()
            | self.shortcuts.filter_scroll.release()
            | self.in_use_scroll.release()
            | self.catalogue_queries.protected();
        let pressed = self.pressed.take();
        let shortcut = self.pressed_shortcut.take();
        let layout_press = self.rows.release();
        if let Some(pressed) = pressed.filter(|pressed| self.target(x, y) == Some(*pressed)) {
            let same_shortcut = match shortcut {
                Some((application, id, operation)) => {
                    matches!(pressed, Target::ShortcutAction(index, released_operation) if released_operation == operation && self.shortcuts.rows.get(index).is_some_and(|row| row.application == application && row.id == id))
                }
                None => true,
            };
            // A row of layouts in use acts on the layout it showed when the
            // button went down, and on no other.
            let same_layout = match pressed {
                Target::InUse(at) | Target::Remove(at) => {
                    layout_press.as_ref().is_some_and(|press| {
                        press.remove == matches!(pressed, Target::Remove(_))
                            && self.in_use.get(at).is_some_and(|row| row.is(&press.id))
                    })
                }
                _ => true,
            };
            if same_shortcut && same_layout {
                self.carry_out(pressed);
            }
        }
        if let Some(rows) = self.rows.take_ready() {
            self.in_use = rows;
        }
        self.catalogue_queries.release();
        if let Some(query) = self.catalogue_queries.take_ready() {
            self.apply_filter(query);
        }
        self.hover = self.target(x, y);
        changed || pressed.is_some()
    }

    fn carry_out(&mut self, target: Target) {
        match target {
            Target::ShortcutRow(index) => {
                self.shortcuts.select(Some(index));
                self.searching = true;
            }
            Target::ShortcutFilter(index) => self.shortcuts.choose_filter(index),
            Target::ShortcutRefresh => self.shortcuts.refresh(false),
            Target::SuperEscape(index) => {
                if let Some(choice) = crate::keyboard::shutdown_shortcut::Choice::ALL
                    .get(index)
                    .copied()
                {
                    self.super_escape.choose(choice);
                }
            }
            Target::ShortcutAction(index, operation) => {
                self.shortcuts.change(index, operation);
                if self.shortcuts.editor.is_some() {
                    self.hover = None;
                    self.searching = true;
                }
            }
            Target::AddCommand => {
                self.shortcuts.add_command();
                self.hover = None;
                self.searching = true;
            }
            Target::CommandField(part) => {
                if let Some(editor) = self.shortcuts.editor.as_mut() {
                    editor.focus = part;
                    self.searching = true;
                }
            }
            Target::CommandTerminal => {
                if let Some(editor) = self.shortcuts.editor.as_mut().filter(|e| !e.pending) {
                    editor.terminal = !editor.terminal;
                }
            }
            Target::CommandSave => self.shortcuts.save_command(),
            Target::CommandCancel => {
                self.shortcuts.cancel_command();
                self.hover = None;
            }
            Target::InUse(index) => {
                if let Some(id) = self.in_use.get(index).map(InUse::id) {
                    self.type_on(&id);
                }
            }
            Target::Remove(index) => {
                if let Some(id) = self.in_use.get(index).map(InUse::id) {
                    self.remove(&id);
                }
            }
            Target::Switch => self.next_switch(),
            Target::Compose => self.next_compose(),
            Target::Reset => self.forget_the_choice(),
            Target::InputMethod => self.turn_input_method_over(),
            Target::LayoutMemory(mode) => self.choose_layout_memory(mode),
            Target::RetryLayoutMemory => {
                if self.layout_memory_retry_available() {
                    self.message.clear();
                    self.layout_memory.refresh();
                    self.poll();
                }
            }
            Target::Catalogue(entry) => {
                if let Some(choice) = self.catalogue.get(entry) {
                    self.add(choice.clone());
                }
            }
            Target::FindCharacter => self.open_character_view(),
            Target::CharacterClose
            | Target::CharacterSearch
            | Target::CharacterScrollbar
            | Target::CharacterRow(_)
            | Target::CharacterCopy(_)
            | Target::CharacterPage(_) => super::character_view::carry_out(self, target),
            Target::Search
            | Target::Scrollbar
            | Target::InUseScrollbar
            | Target::FilterScrollbar
            | Target::ShortcutScrollbar
            | Target::ShortcutSearch => {}
        }
    }

    fn open_character_view(&mut self) {
        if self.characters.is_open() {
            return;
        }
        self.cancel_catalogue_press();
        self.character_view = super::character_view::View::default();
        self.open_characters();
        self.hover = None;
        self.pressed = None;
        self.pressed_shortcut = None;
    }

    pub fn close_character_view(&mut self) {
        if !self.characters.is_open() {
            return;
        }
        self.close_characters();
        self.character_view = super::character_view::View::default();
        self.hover = None;
        self.pressed = None;
    }

    #[must_use]
    pub fn button_state(&self, target: Target, enabled: bool) -> ButtonState {
        if !enabled
            || (matches!(target, Target::LayoutMemory(_)) && !self.layout_memory_available())
            || (target == Target::RetryLayoutMemory && !self.layout_memory_retry_available())
            || (matches!(target, Target::ShortcutAction(_, _) | Target::AddCommand)
                && self.shortcuts.refreshing()
                && self.shortcuts.rows.is_empty())
            || (matches!(target, Target::CommandSave | Target::CommandTerminal)
                && self.shortcuts.editor.as_ref().is_none_or(|e| e.pending))
            || (matches!(
                target,
                Target::InUse(_)
                    | Target::Remove(_)
                    | Target::Switch
                    | Target::Compose
                    | Target::Reset
                    | Target::InputMethod
                    | Target::Catalogue(_)
            ) && self.confirmed.is_none())
        {
            return ButtonState::Disabled;
        }
        if self.pressed == Some(target) {
            return ButtonState::Pressed;
        }
        if self.hover == Some(target) {
            return ButtonState::Hovered;
        }
        ButtonState::Idle
    }

    #[must_use]
    pub fn hovered_button_state(&self) -> Option<ButtonState> {
        let hovered = self.hover?;
        let enabled = match hovered {
            Target::InUse(at) => self.in_use_available(at),
            Target::Remove(at) => self.in_use_removable(at),
            Target::Reset => self.chosen,
            Target::InputMethod => self.input_method_button().1,
            Target::FindCharacter
            | Target::CharacterClose
            | Target::CharacterRow(_)
            | Target::CharacterCopy(_)
            | Target::CharacterPage(_) => super::character_view::enabled(self, hovered),
            _ => true,
        };
        // The search box is a place to type rather than a button, and the
        // thumb is a thing to drag, so neither asks for the pointing hand.
        if matches!(
            hovered,
            Target::Search
                | Target::CommandField(_)
                | Target::Scrollbar
                | Target::InUseScrollbar
                | Target::FilterScrollbar
                | Target::ShortcutScrollbar
                | Target::ShortcutSearch
                | Target::CharacterSearch
                | Target::CharacterScrollbar
        ) {
            return None;
        }
        Some(self.button_state(hovered, enabled))
    }

    pub fn key(&mut self, key: Key, modifiers: TextFieldModifiers, typed: Option<&str>) -> bool {
        if self.characters.is_open() {
            return super::character_view::key(self, key, modifiers, typed);
        }
        if self.shortcuts.open {
            if let Some(editor) = self.shortcuts.editor.as_mut() {
                return match key {
                    Key::Enter => {
                        self.shortcuts.save_command();
                        true
                    }
                    Key::Escape => {
                        self.shortcuts.cancel_command();
                        true
                    }
                    Key::Tab(_) => {
                        use super::command_editor::Part;
                        editor.focus = match editor.focus {
                            Part::Name => Part::Command,
                            Part::Command => Part::Name,
                        };
                        true
                    }
                    Key::Character | Key::Field(_) => {
                        edit_field(editor.field_mut(editor.focus), key, modifiers, typed).0
                    }
                    _ => false,
                };
            }
        }
        if key == Key::Enter && !self.shortcuts.open {
            let changed = self.cancel_catalogue_press();
            let Some(entry) = self.matches.get(self.selected).copied() else {
                return changed;
            };
            self.carry_out(Target::Catalogue(entry));
            return true;
        }
        let named = match key {
            Key::Enter => Some(seeddesk_app_widgets::keys::Key::Enter),
            Key::Escape => Some(seeddesk_app_widgets::keys::Key::Escape),
            Key::Up => Some(seeddesk_app_widgets::keys::Key::Up),
            Key::Down => Some(seeddesk_app_widgets::keys::Key::Down),
            _ => None,
        };
        if let Some(named) = named {
            let (press, symbol) = seeddesk_app_widgets::commands::press(named, typed, modifiers);
            if let Some(entry) = self.command_table().matching(&press, symbol) {
                return self.run_table_command(entry.action);
            }
        }
        if self.shortcuts.open {
            let extent = crate::keyboard::shortcuts::extent(self);
            return match key {
                Key::Up => self.step_shortcut(-1),
                Key::Down => self.step_shortcut(1),
                Key::PageUp => self.shortcuts.scroll.page_by(-1, 0, extent),
                Key::PageDown => self.shortcuts.scroll.page_by(1, 0, extent),
                Key::Home => self
                    .shortcuts
                    .scroll
                    .scroll_by(-(extent.content as isize), extent),
                Key::End => self
                    .shortcuts
                    .scroll
                    .scroll_by(extent.content as isize, extent),
                Key::Escape => {
                    if !self.shortcuts.query.is_empty() {
                        self.shortcuts.query.set("");
                        self.shortcut_query_changed();
                        true
                    } else if self.shortcuts.selected.is_some() {
                        self.shortcuts.select(None);
                        true
                    } else {
                        false
                    }
                }
                // Whatever is typed is a search: the box above the list has
                // the keys whenever no question stands over it.
                Key::Field(_) | Key::Character => {
                    let (handled, changed) =
                        edit_field(&mut self.shortcuts.query, key, modifiers, typed);
                    if changed {
                        self.shortcut_query_changed();
                    }
                    handled
                }
                _ => false,
            };
        }

        match key {
            Key::Up => self.select(-1),
            Key::Down => self.select(1),
            Key::PageUp => self.select(-(self.visible_rows().max(1) as isize)),
            Key::PageDown => self.select(self.visible_rows().max(1) as isize),
            Key::Home => self.select(-(self.matches.len() as isize)),
            Key::End => self.select(self.matches.len() as isize),
            Key::Enter => false,
            Key::Escape => {
                if self.search.is_empty() {
                    return false;
                }
                self.search.set("");
                self.refilter();
                true
            }
            // The clipboard belongs to a window rather than to a field,
            // and this window has none: what is typed here is the name of
            // a layout, and there is nothing to copy out of it.
            Key::Field(_) | Key::Character => {
                let (handled, changed) = edit_field(&mut self.search, key, modifiers, typed);
                if changed {
                    self.refilter();
                }
                handled
            }
            // Nothing on this page is reached by Tab.
            Key::Tab(_) => false,
        }
    }

    fn step_shortcut(&mut self, steps: isize) -> bool {
        let changed = self.shortcuts.step_selection(steps);
        if let Some((top, height)) = self
            .shortcuts
            .selected_index()
            .and_then(|index| crate::keyboard::shortcuts::item_top(self, index))
        {
            let extent = crate::keyboard::shortcuts::extent(self);
            self.shortcuts
                .scroll
                .reveal(top.max(0) as usize, height.max(0) as usize, extent);
        }
        changed
    }

    fn shortcut_query_changed(&mut self) {
        self.shortcuts.scroll = ScrollView::default();
    }

    fn type_on(&mut self, id: &LayoutId) {
        match self.projected.iter().position(|layout| layout.is(id)) {
            Some(at) if at > 0 => self.ask(Edit::MakeFirst(id.clone())),
            _ => {}
        }
    }

    fn remove(&mut self, id: &LayoutId) {
        if !self.projected.iter().any(|layout| layout.is(id)) {
            return;
        }
        if self.projected.len() <= 1 {
            self.say_trouble("A keyboard has to have a layout, so the last one cannot be taken off. Choose another layout first.", &[]);
            return;
        }
        self.ask(Edit::Remove(id.clone()));
    }

    fn add(&mut self, choice: Choice) {
        let mut layouts = self.projected.clone();
        layouts.retain(|layout| layout.layout != choice.layout || layout.variant != choice.variant);
        if layouts.len() + 1 > MAX_GROUPS {
            self.say_trouble("keyboard-limit", &[("maximum", &MAX_GROUPS.to_string())]);
            return;
        }
        self.ask(Edit::Add(InUse {
            layout: choice.layout,
            variant: choice.variant,
            name: choice.name,
        }));
    }

    fn next_switch(&mut self) {
        let compose = self.compose().to_owned();
        if let Some(chosen) = next_option(&self.switches, self.switch(), |switch| {
            !registry::clashes(switch, &compose)
        }) {
            self.ask(Edit::Switch(chosen));
        }
    }

    fn next_compose(&mut self) {
        let switch = self.switch().to_owned();
        let Some(chosen) = next_option(&self.compose_keys, self.compose(), |compose| {
            !registry::clashes(&switch, compose)
        }) else {
            return;
        };
        let takes_altgr = chosen == "compose:ralt" && self.live.right_alt_is_altgr;
        self.ask(Edit::Compose(chosen));
        if takes_altgr {
            self.say_trouble("compose-takes-altgr", &[]);
        }
    }

    fn turn_input_method_over(&mut self) {
        if !self.input_method_button().1 || self.confirmed.is_none() {
            return;
        }
        let engine = if self.input_method.is_some() {
            None
        } else {
            Some(INPUT_METHOD_ENGINE.to_owned())
        };
        self.input_method_intent = Some(engine.clone());
        self.failed_input_method = None;
        self.say_quiet("Changing the input method…");
        self.work.submit(Job::InputMethod(engine));
        self.project(true);
        self.poll();
    }

    fn forget_the_choice(&mut self) {
        if !self.chosen {
            return;
        }
        self.ask(Edit::Reset);
    }

    pub fn foreground_work(&self) -> Option<&seeddesk_app_ui::inventory::WorkSnapshot> {
        if self.work.busy() {
            self.work.work()
        } else if self.layout_memory.busy() {
            self.layout_memory.work()
        } else {
            self.work.work().or_else(|| self.layout_memory.work())
        }
    }

    pub fn choose_layout_memory(&mut self, mode: super::layout_memory::Mode) {
        self.layout_memory.choose(mode);
        self.poll();
    }

    pub fn layout_memory_mode(&self) -> Option<super::layout_memory::Mode> {
        self.layout_memory.confirmed.map(|settings| settings.mode)
    }

    #[cfg(test)]
    pub fn layout_memory_busy(&self) -> bool {
        self.layout_memory.busy()
    }

    #[cfg(test)]
    pub fn layout_memory_failure(&self) -> Option<&Failure> {
        self.layout_memory.failure.as_ref()
    }

    pub(super) fn layout_memory_available(&self) -> bool {
        !self.shortcuts.open
            && (self.layout_memory.requested.is_some() || self.layout_memory.confirmed.is_some())
    }

    fn layout_memory_retry_available(&self) -> bool {
        self.layout_memory.failure.is_some() && !self.layout_memory.busy()
    }

    pub(super) fn selected_layout_memory_mode(&self) -> Option<super::layout_memory::Mode> {
        self.layout_memory
            .requested
            .or_else(|| self.layout_memory_mode())
    }

    pub fn poll(&mut self) -> bool {
        let mut changed = self.layout_memory.poll();
        if changed {
            if let Some(reason) = self.layout_memory.failure.as_ref() {
                reason.publish(&mut self.message);
            }
        }
        while let Some((job, reply, token)) = self.work.receive() {
            let completion = match reply {
                WorkerReply::Answer(Ok(answer)) => {
                    let changed_elsewhere = matches!(answer, Answer::ChangedElsewhere(_));
                    self.confirmed = Some(answer.settings());
                    match &job {
                        Job::Set { through, .. } | Job::Reset { through } if !changed_elsewhere => {
                            self.edits.retain(|pending| pending.seq > *through);
                        }
                        Job::InputMethod(_) if !self.work.has(INPUT_METHOD) => {
                            self.input_method_intent = None;
                        }
                        _ => {}
                    }
                    // Whatever is still asked for is built again on this
                    // answer: after another window's change, that is how
                    // this window's change is made on top of it.
                    self.schedule_layouts();
                    self.project(false);
                    let settled = match job {
                        Job::Set { .. } | Job::Reset { .. } => {
                            !changed_elsewhere && self.edits.is_empty()
                        }
                        Job::InputMethod(_) => self.input_method_intent.is_none(),
                        Job::Query => false,
                    };
                    let words = match job {
                        _ if !settled => None,
                        Job::Query => None,
                        Job::Reset { .. } => Some(match self.projected.first() {
                            Some(layout) => crate::localization::owned_with_detail(
                                "keyboard-reset",
                                &[("layout", &layout.name)],
                                "keyboard-reset-heading",
                                &layout.name,
                            ),
                            None => (
                                crate::localization::owned(
                                    "Back to the desktop's own keyboard.",
                                    &[],
                                ),
                                String::new(),
                            ),
                        }),
                        Job::InputMethod(_) => Some((
                            if self.input_method.is_some() {
                                crate::localization::owned(
                                    "input-method-active",
                                    &[("method", INPUT_METHOD_NAME)],
                                )
                            } else {
                                crate::localization::owned(
                                    "input-method-inactive",
                                    &[("method", INPUT_METHOD_NAME)],
                                )
                            },
                            String::new(),
                        )),
                        Job::Set { layouts, .. } => Some(layouts.first().map_or_else(
                            || {
                                (
                                    crate::localization::owned("The keyboard was changed.", &[]),
                                    String::new(),
                                )
                            },
                            |first| {
                                crate::localization::owned_with_detail(
                                    "keyboard-active",
                                    &[("layout", &first.name)],
                                    "keyboard-active-heading",
                                    &first.name,
                                )
                            },
                        )),
                    };
                    if let Some((words, detail)) = words {
                        self.message
                            .say_owned_with_detail(
                                words,
                                seeddesk_app_widgets::status_line::Tone::Quiet,
                                detail,
                            )
                            .expect("validated Settings status message");
                    }
                    Completion::Succeeded
                }
                failure => {
                    match &job {
                        Job::Set { through, .. } | Job::Reset { through } => {
                            // The window shows the keyboard as it is again; what
                            // was asked for is kept for the close question.
                            let (failed, still): (Vec<_>, Vec<_>) = std::mem::take(&mut self.edits)
                                .into_iter()
                                .partition(|pending| pending.seq <= *through);
                            self.edits = still;
                            self.failed_edits
                                .extend(failed.into_iter().map(|pending| pending.edit));
                        }
                        Job::InputMethod(engine) if !self.work.has(INPUT_METHOD) => {
                            self.failed_input_method = Some(engine.clone());
                            self.input_method_intent = None;
                        }
                        _ => {}
                    }
                    self.schedule_layouts();
                    self.project(false);
                    let reason = match failure {
                        WorkerReply::Answer(Err(reason)) => reason,
                        _ => service::transport_failure(
                            "uncertain: keyboard worker ended without an answer".into(),
                            service::UNREACHABLE,
                            !matches!(job, Job::Query),
                        ),
                    };
                    reason.publish(&mut self.message);
                    Completion::Failed
                }
            };
            self.work.accept(token, completion);
            changed = true;
        }
        let answered = self.characters.poll();
        if answered {
            super::character_view::follow(self);
        }
        changed | answered
    }
}

pub(super) fn edit_field(
    field: &mut Field,
    key: Key,
    modifiers: TextFieldModifiers,
    typed: Option<&str>,
) -> (bool, bool) {
    match key {
        Key::Field(fk) => {
            let before = field.text().to_owned();
            let handled = matches!(field.key(fk, modifiers), Outcome::Edited);
            (handled, field.text() != before)
        }
        Key::Character => {
            let changed = typed.is_some_and(|s| field.insert(s));
            (changed, changed)
        }
        _ => (false, false),
    }
}

fn place_caret(text: &Text, field: &mut Field, area_x: i32, x: f64) {
    let offset = crate::keyboard::geom::whole_pixel(x) - area_x;
    let index = text.index_at_offset(
        &field.display(),
        crate::keyboard::theme::text_size(),
        offset,
    );
    field.place_caret(index, false);
}

#[derive(Clone, Copy)]
enum ActiveField {
    Editor(super::command_editor::Part),
    Characters,
    Shortcuts,
    Layouts,
}

impl App {
    fn active_field(&self) -> ActiveField {
        if let Some(editor) = self
            .shortcuts
            .editor
            .as_ref()
            .filter(|_| self.shortcuts.open)
        {
            ActiveField::Editor(editor.focus)
        } else if self.characters.is_open() {
            ActiveField::Characters
        } else if self.shortcuts.open {
            ActiveField::Shortcuts
        } else {
            ActiveField::Layouts
        }
    }
}

impl seeddesk_app_widgets::field_input::Host for App {
    fn text_field(&self) -> Option<seeddesk_app_widgets::field_input::View<'_>> {
        if !self.searching {
            return None;
        }
        let (field, area) = match self.active_field() {
            ActiveField::Editor(part) => {
                let editor = self.shortcuts.editor.as_ref()?;
                let (_, area) = super::command_editor::layout(self, editor).field(part);
                (editor.field(part), area)
            }
            ActiveField::Characters => (
                &self.character_view.search,
                super::character_view::compute(self).search_text,
            ),
            ActiveField::Shortcuts => (
                &self.shortcuts.query,
                crate::keyboard::shortcuts::layout(self).search_text,
            ),
            ActiveField::Layouts => (
                &self.search,
                crate::keyboard::layout::compute(self).catalogue.search_text,
            ),
        };
        Some(crate::keyboard::theme::field().view(&self.text, field, area))
    }

    fn focus_text_field_at(&mut self, x: f64, y: f64) -> bool {
        let inside = match self.active_field() {
            ActiveField::Editor(_) => {
                use super::command_editor::Part;
                let editor = self.shortcuts.editor.as_ref().expect("open command editor");
                let placed = super::command_editor::layout(self, editor);
                let Some(part) = [Part::Name, Part::Command]
                    .into_iter()
                    .find(|part| placed.field(*part).0.holds(x, y))
                else {
                    return false;
                };
                if let Some(editor) = self.shortcuts.editor.as_mut() {
                    editor.focus = part;
                }
                true
            }
            ActiveField::Characters => super::character_view::compute(self).search.holds(x, y),
            ActiveField::Shortcuts => crate::keyboard::shortcuts::layout(self).search.holds(x, y),
            ActiveField::Layouts => crate::keyboard::layout::compute(self)
                .catalogue
                .search
                .holds(x, y),
        };
        if inside {
            self.searching = true;
        }
        inside
    }

    fn text_field_mut(&mut self) -> Option<&mut seeddesk_app_widgets::field::Field> {
        if !self.searching {
            return None;
        }
        match self.active_field() {
            ActiveField::Editor(part) => Some(self.shortcuts.editor.as_mut()?.field_mut(part)),
            ActiveField::Characters => Some(&mut self.character_view.search),
            ActiveField::Shortcuts => Some(&mut self.shortcuts.query),
            ActiveField::Layouts => Some(&mut self.search),
        }
    }

    fn text_field_changed(&mut self) {
        match self.active_field() {
            ActiveField::Editor(_) => {}
            ActiveField::Shortcuts => self.shortcut_query_changed(),
            ActiveField::Characters => super::character_view::query_changed(self),
            ActiveField::Layouts => self.refilter(),
        }
    }
}

/// Replaces or removes the XKB option starting with `kind` (`grp:` or `compose:`) while preserving
/// all other desktop options such as swapped Caps Lock.
fn options_with(options: &str, kind: &str, chosen: &str) -> String {
    let mut options = options
        .split(',')
        .filter(|option| !option.is_empty() && !option.starts_with(kind))
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if !chosen.is_empty() {
        options.push(chosen.to_owned());
    }
    options.join(",")
}

fn next_option(
    offered: &[KeyOption],
    current: &str,
    allowed: impl Fn(&str) -> bool,
) -> Option<String> {
    let start = offered
        .iter()
        .position(|option| option.option == current)
        .map_or(0, |at| at + 1);
    (0..offered.len())
        .map(|step| &offered[(start + step) % offered.len()])
        .find(|option| option.option != current && allowed(&option.option))
        .map(|option| option.option.clone())
}

/// Whether this machine has the input method this window offers, as the
/// desktop's own launch would find it: an executable on the search path.
fn input_method_installed() -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::env::var_os("PATH").is_some_and(|path| {
        std::env::split_paths(&path).any(|directory| {
            std::fs::metadata(directory.join(INPUT_METHOD_ENGINE)).is_ok_and(|metadata| {
                metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
            })
        })
    })
}

impl App {
    fn command_targets(&self) -> Vec<(Target, String)> {
        let mut targets = vec![
            (Target::Reset, t("Reset keyboard layouts").into()),
            (Target::Switch, t("Change layout switching key").into()),
            (Target::Compose, t("Change Compose key").into()),
            (Target::InputMethod, self.input_method_button().0),
            (
                Target::LayoutMemory(super::layout_memory::Mode::Global),
                t("Use the same layout in all windows").into(),
            ),
            (
                Target::LayoutMemory(super::layout_memory::Mode::PerWindow),
                t("Remember a layout for each open window").into(),
            ),
            (Target::FindCharacter, t("Find a character").into()),
            (Target::CharacterClose, t("Close character search").into()),
            (
                Target::CharacterPage(super::character_view::FIRST_PAGE),
                t("First page of characters").into(),
            ),
            (
                Target::CharacterPage(super::character_view::NEXT_PAGE),
                t("Next page of characters").into(),
            ),
            (
                Target::CharacterPage(super::character_view::RETRY),
                t("Search for characters again").into(),
            ),
        ];
        if let Some(character) = self.characters.review() {
            targets.push((
                Target::CharacterCopy(character.scalar),
                crate::localization::message(
                    "character-copy",
                    &[("character", &super::character_view::row_label(character))],
                ),
            ));
        }
        for (index, layout) in self.in_use.iter().enumerate() {
            targets.push((
                Target::InUse(index),
                crate::localization::message_with_detail(
                    "layout-type",
                    &[("layout", &layout.name)],
                    "layout-type-heading",
                    &layout.name,
                ),
            ));
            targets.push((
                Target::Remove(index),
                crate::localization::message_with_detail(
                    "layout-remove",
                    &[("layout", &layout.name)],
                    "layout-remove-heading",
                    &layout.name,
                ),
            ));
        }
        targets.extend(self.matches.iter().filter_map(|at| {
            self.catalogue.get(*at).map(|choice| {
                (
                    Target::Catalogue(*at),
                    crate::localization::message_with_detail(
                        "layout-add",
                        &[("layout", &choice.name)],
                        "layout-add-heading",
                        &choice.name,
                    ),
                )
            })
        }));
        targets.extend(
            crate::keyboard::shutdown_shortcut::Choice::ALL
                .into_iter()
                .enumerate()
                .map(|(index, choice)| {
                    (
                        Target::SuperEscape(index),
                        crate::localization::message(
                            "shutdown-choice",
                            &[("choice", choice.label())],
                        ),
                    )
                }),
        );
        if self.view == View::AppShortcuts {
            targets.push((Target::ShortcutRefresh, t("Refresh shortcuts").into()));
        }
        // Only the chosen row's operations: they are the buttons the window
        // shows, and a palette listing every operation of every action would
        // be a list nobody could read.
        if let Some((index, row)) = self
            .shortcuts
            .selected_index()
            .and_then(|index| self.shortcuts.rows.get(index).map(|row| (index, row)))
        {
            targets.extend(
                crate::keyboard::desktop_shortcuts::operations(row)
                    .into_iter()
                    .enumerate()
                    .map(|(operation, _)| {
                        (
                            Target::ShortcutAction(index, operation),
                            crate::keyboard::desktop_shortcuts::operation_description(
                                row, operation,
                            ),
                        )
                    }),
            );
        }
        targets.push((
            Target::RetryLayoutMemory,
            t("Retry layout preference").into(),
        ));
        targets.extend([
            (Target::AddCommand, t("Add a custom command").into()),
            (Target::CommandSave, t("Save the custom command").into()),
            (Target::CommandCancel, t("Cancel the custom command").into()),
            (
                Target::CommandTerminal,
                t("Run the custom command in a terminal").into(),
            ),
        ]);
        targets
    }
    pub fn command_table(&self) -> seeddesk_app_widgets::commands::Table<u32> {
        use seeddesk_app_drawing::icon::Common;
        use seeddesk_app_widgets::{
            commands::{Command, Shortcut, Table},
            keys::Key as Shared,
        };
        let editor = self
            .shortcuts
            .editor
            .as_ref()
            .filter(|_| self.shortcuts.open);
        let mut table = Table::new(self.command_targets().into_iter().enumerate().map(
            |(i, (target, name))| {
                let asked = matches!(
                    target,
                    Target::CommandField(_)
                        | Target::CommandTerminal
                        | Target::CommandSave
                        | Target::CommandCancel
                );
                // While the command question stands, it is the only thing
                // on the window to answer.
                let mut entry = Command::new(i as u32, name, Common::Grip).enabled(
                    editor.is_some() == asked
                        && match target {
                            Target::CommandSave | Target::CommandTerminal => {
                                editor.is_some_and(|e| !e.pending)
                            }
                            Target::CommandCancel | Target::CommandField(_) => editor.is_some(),
                            Target::AddCommand => {
                                self.shortcuts.open
                                    && self.shortcuts.desktop
                                    && !self.shortcuts.refreshing()
                            }
                            Target::ShortcutAction(index, _)
                                if self.shortcuts.refreshing()
                                    || self
                                        .shortcuts
                                        .rows
                                        .get(index)
                                        .is_none_or(|r| r.kind == "fixed") =>
                            {
                                false
                            }
                            Target::InUse(_)
                            | Target::Remove(_)
                            | Target::Switch
                            | Target::Compose
                            | Target::Reset
                            | Target::InputMethod
                            | Target::Catalogue(_)
                                if self.confirmed.is_none() =>
                            {
                                false
                            }
                            Target::ShortcutRefresh => {
                                self.view == View::AppShortcuts && !self.shortcuts.refreshing()
                            }
                            Target::FindCharacter
                            | Target::CharacterClose
                            | Target::CharacterSearch
                            | Target::CharacterScrollbar
                            | Target::CharacterRow(_)
                            | Target::CharacterCopy(_)
                            | Target::CharacterPage(_) => {
                                super::character_view::enabled(self, target)
                            }
                            Target::InputMethod => {
                                !self.shortcuts.open && self.input_method_button().1
                            }
                            Target::LayoutMemory(_) => self.layout_memory_available(),
                            Target::RetryLayoutMemory => self.layout_memory_retry_available(),
                            Target::Remove(index) => {
                                !self.shortcuts.open && self.in_use_removable(index)
                            }
                            Target::InUse(index) => {
                                !self.shortcuts.open
                                    && !self.characters.is_open()
                                    && self.in_use_available(index)
                            }
                            Target::Reset => !self.shortcuts.open && self.chosen,
                            Target::SuperEscape(_) => self.view == View::DesktopShortcuts,
                            Target::ShortcutAction(_, _) => self.shortcuts.open,
                            _ => !self.shortcuts.open && !self.characters.is_open(),
                        },
                );
                match target {
                    Target::LayoutMemory(mode) => {
                        entry = entry.checked(self.selected_layout_memory_mode() == Some(mode));
                        if self.layout_memory.busy() && self.layout_memory.requested.is_some() {
                            entry = entry.detail(t("Updating layout preference…"));
                        }
                    }
                    Target::SuperEscape(index) => {
                        entry = entry.checked(
                            self.super_escape.choice
                                == crate::keyboard::shutdown_shortcut::Choice::ALL
                                    .get(index)
                                    .copied(),
                        );
                    }
                    Target::Catalogue(catalogue_entry)
                        if !self.shortcuts.open
                            && !self.characters.is_open()
                            && self.matches.get(self.selected) == Some(&catalogue_entry) =>
                    {
                        entry = entry.shortcut(Shortcut::named(Shared::Enter).any_modifiers())
                    }
                    Target::ShortcutAction(_, 0) if self.shortcuts.open && editor.is_none() => {
                        entry = entry.shortcut(Shortcut::named(Shared::Enter).any_modifiers())
                    }
                    Target::CommandSave if editor.is_some() => {
                        entry = entry.shortcut(Shortcut::named(Shared::Enter).any_modifiers())
                    }
                    Target::CommandCancel if editor.is_some() => {
                        entry = entry.shortcut(Shortcut::named(Shared::Escape).any_modifiers())
                    }
                    Target::CommandTerminal => {
                        entry = entry.checked(editor.is_some_and(|e| e.terminal));
                    }
                    Target::CharacterCopy(_) => {
                        entry = entry.shortcut(Shortcut::named(Shared::Enter).any_modifiers())
                    }
                    Target::CharacterClose if self.character_view.search.is_empty() => {
                        entry = entry.shortcut(Shortcut::named(Shared::Escape).any_modifiers())
                    }
                    _ => {}
                }
                entry
            },
        ));
        let layouts_shown = !self.shortcuts.open && !self.characters.is_open();
        let mut dismiss = Command::new(10_000, t("Clear layout search"), Common::Close)
            .enabled(layouts_shown && !self.search.is_empty());
        if layouts_shown {
            dismiss = dismiss.shortcut(Shortcut::named(Shared::Escape).any_modifiers());
        }
        table.commands.push(dismiss);
        let clear = !self.character_view.search.is_empty();
        let mut clear_characters = Command::new(10_001, t("Clear character search"), Common::Close)
            .enabled(self.characters.is_open() && clear);
        if self.characters.is_open() && clear {
            clear_characters =
                clear_characters.shortcut(Shortcut::named(Shared::Escape).any_modifiers());
        }
        table.commands.push(clear_characters);
        table
    }
    pub fn run_table_command(&mut self, action: u32) -> bool {
        if !self.command_table().get(action).is_some_and(|c| c.enabled) {
            return false;
        }
        if action == 10_000 {
            self.search.set("");
            self.refilter();
            return true;
        }
        if action == 10_001 {
            self.character_view.search.set("");
            super::character_view::query_changed(self);
            return true;
        }
        let Some((target, _)) = self.command_targets().get(action as usize).cloned() else {
            return false;
        };
        self.carry_out(target);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keyboard::fixture;

    #[test]
    fn layout_memory_command_choices_reach_the_typed_service_without_changing_layouts() {
        use super::super::layout_memory::Mode;
        use seeddesk_locale::Language;
        use std::{cell::RefCell, rc::Rc};
        seeddesk_settings_ui::test_support::with_language(Language::English, || {
            let mut app = fixture::app();
            let in_use = app.in_use.clone();
            let options = app.options.clone();
            let seen = Rc::new(RefCell::new(Vec::new()));
            let requests = seen.clone();
            service::stand_a_desktop_up(move |body| {
                let request: serde_json::Value = serde_json::from_slice(body).unwrap();
                requests.borrow_mut().push(request.clone());
                Ok(serde_json::to_vec(&serde_json::json!({
                    "result":"layout_memory", "version":1, "mode":request["mode"],
                    "status": if request["mode"] == "global" { "global" } else { "ready" },
                }))
                .unwrap())
            });
            let global = "Use the same layout in all windows";
            let per_window = "Remember a layout for each open window";
            let choice = |app: &App, name: &str| {
                seeddesk_settings_ui::test_support::command_by_name(&app.command_table(), name)
                    .clone()
            };
            assert!(choice(&app, global).checked);
            assert!(!choice(&app, per_window).checked);
            for (mode, label) in [(Mode::PerWindow, per_window), (Mode::Global, global)] {
                assert!(app.run_table_command(choice(&app, label).action));
                assert_eq!(app.layout_memory_mode(), Some(mode));
                assert!(choice(&app, label).checked);
                assert_eq!(
                    seen.borrow().last().unwrap(),
                    &serde_json::json!({
                        "operation":"set_layout_memory", "service":"keyboard", "version":1, "mode":mode,
                    })
                );
            }
            assert_eq!(seen.borrow().len(), 2);
            assert_eq!(app.in_use, in_use);
            assert_eq!(app.options, options);
            app.layout_memory.confirmed = None;
            for label in [global, per_window] {
                let command = choice(&app, label);
                assert!(!command.enabled && !command.checked);
                assert!(!app.run_table_command(command.action));
            }
            assert_eq!(seen.borrow().len(), 2);
        });
    }

    #[test]
    fn pressing_a_layout_memory_answer_saves_it_and_marks_it() {
        use super::super::{inspect, layout_memory::Mode};
        let mut app = fixture::app();
        let marked = |app: &App| {
            let all = inspect::inventory(app, 1024);
            assert!(all.nodes_complete);
            layout::MEMORY_MODES.map(|(_, words)| {
                let node = (all.nodes.iter())
                    .find(|node| node.label == words)
                    .unwrap_or_else(|| panic!("{words} is described"));
                assert_eq!(node.role, seeddesk_app_widgets::choice::ROLE);
                (node.interaction.enabled, node.interaction.checked)
            })
        };
        assert_eq!(marked(&app), [(true, Some(true)), (true, Some(false))]);
        for (at, mode) in [(1, Mode::PerWindow), (0, Mode::Global)] {
            let row = layout::compute(&app).in_use.memory[at].row;
            let (x, y) = (f64::from(row.centre_x()), f64::from(row.centre_y()));
            app.pointer_moved(x, y);
            assert_eq!(app.hovered_button_state(), Some(ButtonState::Hovered));
            app.press(x, y);
            app.release(x, y);
            assert_eq!(app.layout_memory_mode(), Some(mode));
            assert_eq!(marked(&app)[at], (true, Some(true)));
            assert_eq!(marked(&app)[1 - at], (true, Some(false)));
        }
        // Nothing has said which of them stands, so neither can be chosen.
        app.layout_memory.confirmed = None;
        assert_eq!(marked(&app), [(false, Some(false)); 2]);
    }

    #[test]
    fn the_full_column_is_dragged_by_its_scrollbar_and_the_wheel_moves_what_it_is_over() {
        let mut app = fixture::app();
        app.in_use = fixture::in_use(&app, "de,us,fr,es", ",,,");
        app.resized(850, 480);
        let column = layout::compute(&app).in_use;
        assert!(column.bar.is_shown());
        let (x, y) = column.bar.thumb.middle();
        assert!(app.press(x, y));
        assert!(app.pointer_moved(x, f64::from(column.bar.track.bottom())));
        app.release(x, y);
        assert!(!app.in_use_scroll.held());
        assert_eq!(app.in_use_scroll.offset(), column.extent.furthest());
        let (x, y) = column.viewport.middle();
        assert!(app.scroll_at(x, y, -1_000));
        assert_eq!((app.in_use_scroll.offset(), app.scroll.offset()), (0, 0));
        let (x, y) = layout::compute(&app).catalogue.rows_area.middle();
        assert!(app.scroll_at(x, y, 3));
        assert_eq!((app.in_use_scroll.offset(), app.scroll.offset()), (0, 3));
    }

    #[test]
    fn a_shortcut_tab_types_into_its_own_search_and_never_the_layouts() {
        use seeddesk_app_widgets::field_input::{Clipboard, Input};
        let mut app = fixture::shortcut_app(View::DesktopShortcuts);
        app.search.set("english");
        let mut input = Input::new(Clipboard::default());
        input.focus(&mut app, true);
        assert!(input.key(&mut app, 0x78, Some("x"), TextFieldModifiers::default()));
        assert_eq!(app.shortcuts.query.text(), "x");
        assert_eq!(app.search.text(), "english");
    }

    #[test]
    fn the_layouts_in_use_are_read_out_of_the_lists_the_desktop_states() {
        let app = fixture::app();
        let layouts = app.layouts_of("de,us", "nodeadkeys,");
        assert_eq!(layouts.len(), 2);
        assert_eq!(layouts[0].code(), "de(nodeadkeys)");
        assert_eq!(layouts[0].name, "German (no dead keys)");
        assert_eq!(layouts[1].code(), "us");
        assert_eq!(layouts[1].name, "English (US)");
    }

    #[test]
    fn a_layout_with_no_variant_list_of_its_own_still_reads() {
        let app = fixture::app();
        let layouts = app.layouts_of("de,us", "");
        assert_eq!(layouts.len(), 2);
        assert_eq!(layouts[0].code(), "de");
        assert_eq!(layouts[1].code(), "us");
        assert!(app.layouts_of("", "").is_empty());
    }

    #[test]
    fn a_layout_the_machine_has_no_name_for_is_called_what_it_is() {
        let app = fixture::app();
        let layouts = app.layouts_of("zz", "");
        assert_eq!(layouts[0].name, "zz");
        let variant = app.layouts_of("zz", "odd");
        assert_eq!(variant[0].name, "zz(odd)");
    }

    #[test]
    fn only_five_layouts_of_a_list_that_names_more_are_taken() {
        let app = fixture::app();
        assert_eq!(
            app.layouts_of("de,us,fr,es,it", "").len(),
            MAX_GROUPS,
            "the compositor compiles four and drops the rest, so four is what is shown"
        );
    }

    #[test]
    fn the_switching_key_is_read_out_of_the_options_beside_everything_else() {
        let mut app = fixture::app();
        app.options = "compose:ralt,grp:alt_shift_toggle".to_owned();
        assert_eq!(app.switch(), "grp:alt_shift_toggle");
        assert_eq!(app.switch_name(), "Alt+Shift");
        app.options = "compose:ralt".to_owned();
        assert_eq!(app.switch(), "");
        assert_eq!(app.switch_name(), "Nothing");
    }

    #[test]
    fn choosing_a_switching_key_keeps_every_other_option_the_desktop_has() {
        let mut app = fixture::app();
        app.options = "compose:ralt,grp:alt_shift_toggle".to_owned();
        assert_eq!(
            options_with(&app.options, "grp:", "grp:ctrl_shift_toggle"),
            "compose:ralt,grp:ctrl_shift_toggle"
        );
        assert_eq!(
            options_with(&app.options, "grp:", ""),
            "compose:ralt",
            "switching with nothing takes the switching key off and nothing else"
        );
    }

    #[test]
    fn the_compose_key_is_read_and_chosen_beside_everything_else() {
        let mut app = fixture::app();
        app.options = "caps:swapescape,compose:menu,grp:alt_shift_toggle".to_owned();
        assert_eq!(app.compose(), "compose:menu");
        assert_eq!(app.compose_name(), "Menu");
        assert_eq!(
            options_with(&app.options, "compose:", "compose:caps"),
            "caps:swapescape,grp:alt_shift_toggle,compose:caps"
        );
        assert_eq!(
            options_with(&app.options, "compose:", ""),
            "caps:swapescape,grp:alt_shift_toggle",
            "no Compose key takes the Compose key off and nothing else"
        );
        app.options = "grp:alt_shift_toggle".to_owned();
        assert_eq!(app.compose(), "");
        assert_eq!(app.compose_name(), "Nothing");
    }

    #[test]
    fn the_compose_key_cycles_through_what_this_machine_offers() {
        let mut app = fixture::app_with("us", "", "grp:alt_shift_toggle");
        assert_eq!(app.compose(), "");
        app.carry_out(Target::Compose);
        assert_eq!(app.compose(), app.compose_keys[1].option);
        assert_eq!(
            app.switch(),
            "grp:alt_shift_toggle",
            "the switching key stays as it was"
        );
        for _ in 1..app.compose_keys.len() {
            app.carry_out(Target::Compose);
        }
        assert_eq!(app.compose(), "", "round to no Compose key at all");
        assert!(!app.message.is_trouble());
    }

    /// Caps Lock cannot both switch layouts and start Compose sequences, so
    /// each button steps past the key the other one holds rather than quietly
    /// breaking it.
    #[test]
    fn neither_button_offers_the_key_the_other_holds() {
        let mut app = fixture::app_with("us", "", "grp:caps_toggle");
        for _ in 0..app.compose_keys.len() * 2 {
            app.carry_out(Target::Compose);
            assert_ne!(app.compose(), "compose:caps");
            assert_eq!(app.switch(), "grp:caps_toggle");
        }
        let mut app = fixture::app_with("us", "", "compose:caps");
        for _ in 0..app.switches.len() * 2 {
            app.carry_out(Target::Switch);
            assert!(!registry::clashes(app.switch(), "compose:caps"));
            assert_eq!(app.compose(), "compose:caps");
        }
    }

    #[test]
    fn putting_compose_on_altgr_says_what_it_takes_away() {
        for (layout, warned) in [("de", true), ("us", false)] {
            let mut app = fixture::app_with(layout, "", "compose:menu");
            app.keymap_changed(&fixture::keymap(layout));
            app.carry_out(Target::Compose);
            assert_eq!(app.compose(), "compose:ralt");
            assert_eq!(app.message.is_trouble(), warned, "{layout}");
            if warned {
                assert!(
                    app.message.text().contains("AltGr"),
                    "{}",
                    app.message.text()
                );
            }
        }
    }

    /// A press on the scrollbar's track beside the thumb brings the thumb
    /// there at once, and the list with it; the thumb then follows the
    /// pointer, off the window as well, until the button comes up.
    #[test]
    fn a_press_on_the_scrollbars_track_moves_the_list() {
        let mut app = fixture::app();
        let catalogue = layout::compute(&app).catalogue;
        assert!(catalogue.bar.is_shown());
        let x = f64::from(catalogue.bar.track.x + catalogue.bar.track.width / 2);
        let bottom = f64::from(catalogue.bar.track.bottom() - 1);
        assert_eq!(app.target(x, bottom), Some(Target::Scrollbar));
        app.pointer_moved(x, bottom);
        app.press(x, bottom);
        assert_eq!(app.scroll.offset(), catalogue.extent.furthest());
        assert_eq!(app.selected, 0, "scrolling chooses nothing");
        assert!(app.pointer_moved(x, -500.0));
        assert_eq!(app.scroll.offset(), 0, "the thumb followed the pointer");
        app.release(x, -500.0);
        app.pointer_moved(x, bottom);
        assert_eq!(app.scroll.offset(), 0, "and was let go");
    }

    #[test]
    fn the_wheel_moves_the_list_the_way_it_was_turned() {
        let mut app = fixture::app();
        assert_eq!(app.scroll.offset(), 0);
        assert!(app.scroll_by(3), "the machine has more layouts than fit");
        assert_eq!(
            app.scroll.offset(),
            3,
            "turning the wheel away shows the rows below"
        );
        assert!(app.scroll_by(-2));
        assert_eq!(app.scroll.offset(), 1);
        assert!(app.scroll_by(-4));
        assert_eq!(app.scroll.offset(), 0);
        assert!(!app.scroll_by(-1), "the top of the list is the top");
        let visible = app.visible_rows();
        app.scroll_by(app.catalogue.len() as isize);
        assert_eq!(
            app.scroll.offset(),
            app.catalogue.len() - visible,
            "and the last row is the end of it"
        );
    }

    #[test]
    fn a_search_offers_the_layouts_themselves_before_the_variants_of_others() {
        let mut app = fixture::app();
        app.search.set("english");
        app.refilter();
        let first = app.catalogue[app.matches[0]].clone();
        assert!(
            first.variant.is_empty(),
            "a whole layout comes before any variant: {}",
            first.name
        );
        let names = app
            .matches
            .iter()
            .map(|at| app.catalogue[*at].name.as_str())
            .collect::<Vec<_>>();
        let base = names
            .iter()
            .position(|name| *name == "English (US)")
            .expect("this machine has English (US)");
        let variant = names
            .iter()
            .position(|name| name.contains("Macintosh"))
            .expect("and a Macintosh variant of some English keyboard");
        assert!(base < variant, "{names:?}");
        app.search.set("");
        app.refilter();
        assert_eq!(app.matches, (0..app.catalogue.len()).collect::<Vec<_>>());
    }

    #[test]
    fn a_search_matches_every_word_of_it_in_any_order() {
        let mut app = fixture::app();
        app.search.set("german dead");
        app.refilter();
        let names = app
            .matches
            .iter()
            .map(|at| app.catalogue[*at].name.as_str())
            .collect::<Vec<_>>();
        assert!(
            names.iter().all(|name| name.contains("German")),
            "{names:?}"
        );
        assert!(names.contains(&"German (no dead keys)"));
    }

    #[test]
    fn a_search_that_matches_nothing_leaves_no_row_to_walk_to() {
        let mut app = fixture::app();
        app.search.set("nothing is called this");
        app.refilter();
        assert!(app.matches.is_empty());
        assert!(!app.key(Key::Down, TextFieldModifiers::default(), None));
        assert!(!app.key(Key::Enter, TextFieldModifiers::default(), None));
    }

    #[test]
    fn the_layout_typing_now_is_the_compositors_answer_rather_than_this_windows() {
        let mut app = fixture::app();
        app.in_use = app.layouts_of("de", "");
        assert_eq!(
            app.typing_now(),
            Some("German"),
            "before a keymap arrives, what the desktop is set up with is the best answer there is"
        );
        app.live = Live {
            groups: vec!["English (US)".to_owned()],
            active: 0,
            right_alt_is_altgr: false,
        };
        assert_eq!(
            app.typing_now(),
            Some("English (US)"),
            "and once one has, the keymap is the answer even when it disagrees"
        );
    }

    #[test]
    fn a_keyboard_taken_away_leaves_no_layout_said_to_be_typing() {
        let mut app = fixture::app();
        app.in_use = app.layouts_of("de", "");
        app.keymap_changed(&fixture::keymap("de,us"));
        app.group_changed(1);
        assert_eq!(app.typing_now(), Some("English (US)"));
        assert!(app.keyboard_left());
        assert_eq!(
            app.typing_now(),
            Some("German"),
            "with no keymap, what the desktop is set up with is the answer again"
        );
        assert!(!app.keyboard_left(), "a second removal changes nothing");
    }

    #[test]
    fn a_keymap_that_says_the_same_thing_changes_nothing() {
        let mut app = fixture::app();
        let keymap = fixture::keymap("de,us");
        assert!(app.keymap_changed(&keymap));
        assert_eq!(app.live.groups, ["German", "English (US)"]);
        assert!(!app.keymap_changed(&keymap));
    }

    #[test]
    fn a_shorter_keymap_never_leaves_a_group_nothing_names() {
        let mut app = fixture::app();
        app.keymap_changed(&fixture::keymap("de,us"));
        app.group_changed(1);
        assert_eq!(app.typing_now(), Some("English (US)"));
        app.keymap_changed(&fixture::keymap("fr"));
        assert_eq!(
            app.typing_now(),
            Some("French"),
            "a keymap with one layout is typing in that one, whichever group was active before"
        );
    }

    #[test]
    fn the_caret_stands_in_the_search_box_only_while_this_window_has_the_keys() {
        let mut app = fixture::app();
        assert!(
            app.searching,
            "a window that just opened is being typed into"
        );
        assert!(app.typing_here(false));
        assert!(!app.searching);
        assert!(
            !app.typing_here(false),
            "being told twice is not a reason to draw again"
        );
        assert!(app.typing_here(true));
    }

    #[test]
    fn the_pointing_hand_is_offered_by_every_button_and_by_nothing_else() {
        let mut app = fixture::app_with("de,us", "", "");
        for (target, wanted) in [
            (Target::InUse(1), Some(ButtonState::Hovered)),
            (Target::Remove(0), Some(ButtonState::Hovered)),
            (Target::Switch, Some(ButtonState::Hovered)),
            (Target::Catalogue(0), Some(ButtonState::Hovered)),
            (Target::Search, None),
            (Target::Scrollbar, None),
        ] {
            app.hover = Some(target);
            assert_eq!(app.hovered_button_state(), wanted, "{target:?}");
        }
        app.hover = None;
        assert_eq!(app.hovered_button_state(), None);
    }

    #[test]
    fn a_button_that_can_do_nothing_says_so_rather_than_offering_a_hand() {
        let mut app = fixture::app();
        app.in_use = app.layouts_of("de", "");
        app.chosen = false;
        app.hover = Some(Target::Remove(0));
        assert_eq!(
            app.hovered_button_state(),
            Some(ButtonState::Disabled),
            "the last layout cannot be taken off"
        );
        app.hover = Some(Target::Reset);
        assert_eq!(
            app.hovered_button_state(),
            Some(ButtonState::Disabled),
            "and there is nothing to give back while nobody has chosen anything"
        );
    }

    #[test]
    fn taking_the_last_layout_off_is_refused_in_words_a_person_can_act_on() {
        let mut app = fixture::app();
        app.remove(&app.in_use[0].id());
        assert!(app.message.is_trouble());
        assert!(app.message.text().contains("has to have a layout"));
        assert_eq!(app.in_use.len(), 1, "and nothing was taken off");
    }

    pub(super) fn controlled_lane() -> (
        Lane<Job>,
        seeddesk_settings_ui::test_support::ControlledLane<Job, Result<Answer, Failure>>,
    ) {
        let sent = seeddesk_settings_ui::test_support::ControlledLane::new();
        let lane = Lane {
            start: sent.starter(),
            ..Lane::default()
        };
        (lane, sent)
    }

    pub(super) fn test_settings(layout: &str) -> Settings {
        Settings {
            layout: layout.into(),
            chosen: layout != fixture::DEFAULT_LAYOUT,
            default_layout: fixture::DEFAULT_LAYOUT.into(),
            ..Settings::default()
        }
    }

    #[track_caller]
    pub(super) fn test_choice(app: &App, layout: &str) -> Choice {
        app.catalogue
            .iter()
            .find(|choice| choice.layout == layout && choice.variant.is_empty())
            .unwrap_or_else(|| panic!("this machine has layout {layout:?}"))
            .clone()
    }

    pub(super) fn test_codes(layouts: &[InUse]) -> Vec<String> {
        layouts.iter().map(InUse::code).collect()
    }

    #[track_caller]
    pub(super) fn deliver(
        app: &mut App,
        sent: &seeddesk_settings_ui::test_support::ControlledLane<Job, Result<Answer, Failure>>,
        index: usize,
        reply: Result<Answer, Failure>,
    ) -> bool {
        sent.reply(index, reply);
        app.poll()
    }

    #[track_caller]
    pub(super) fn deliver_kb(
        app: &mut App,
        sent: &seeddesk_settings_ui::test_support::ControlledLane<Job, Result<Answer, Failure>>,
        index: usize,
        layout: &str,
    ) -> bool {
        deliver(
            app,
            sent,
            index,
            Ok(Answer::Keyboard(test_settings(layout))),
        )
    }

    #[track_caller]
    pub(super) fn deliver_elsewhere(
        app: &mut App,
        sent: &seeddesk_settings_ui::test_support::ControlledLane<Job, Result<Answer, Failure>>,
        index: usize,
        layout: &str,
    ) -> bool {
        deliver(
            app,
            sent,
            index,
            Ok(Answer::ChangedElsewhere(test_settings(layout))),
        )
    }

    #[track_caller]
    pub(super) fn add_layout(app: &mut App, layout: &str) {
        let chosen = test_choice(app, layout);
        app.add(chosen);
    }

    #[track_caller]
    pub(super) fn assert_set_layout(
        sent: &seeddesk_settings_ui::test_support::ControlledLane<Job, Result<Answer, Failure>>,
        index: usize,
        wanted: &str,
    ) {
        sent.with_calls(|calls| {
            assert!(
                matches!(&calls[index].0, Job::Set { layout, .. } if layout == wanted),
                "expected Set({wanted:?}) at {index}, got {:?}",
                calls[index].0
            );
        });
    }

    #[test]
    fn a_fifth_layout_is_refused_rather_than_silently_dropped() {
        let mut app = fixture::app_with("de,us,fr,es", "", "");
        add_layout(&mut app, "it");
        assert!(app.message.is_trouble());
        assert!(app.message.text().contains("Take one off"));
        assert_eq!(app.in_use.len(), 4);
    }

    #[test]
    fn a_desktop_refusal_is_what_the_window_says_rather_than_a_summary_of_it() {
        let mut app = fixture::app();
        app.in_use = fixture::in_use(&app, "de", "");
        let reason = "A keyboard holds 4 layouts at once. Take one off, then add this one.";
        fixture::stand_a_refusing_desktop_up(reason);
        add_layout(&mut app, "us");
        assert!(app.message.is_trouble());
        assert_eq!(app.message.text(), reason);
        assert_eq!(
            app.in_use.len(),
            1,
            "a refused change leaves the window showing what the desktop still has"
        );
    }

    #[test]
    fn a_chosen_layout_is_asked_for_and_becomes_the_one_typed_on() {
        let mut app = fixture::app();
        app.in_use = fixture::in_use(&app, "de", "");
        add_layout(&mut app, "us");
        assert!(!app.message.is_trouble(), "{}", app.message.text());
        assert_eq!(app.message.text(), "Now typing on English (US).");
        assert_eq!(
            test_codes(&app.in_use),
            ["us", "de"],
            "the layout just chosen is the one the session types in"
        );
        assert!(app.chosen);
    }

    #[test]
    fn pressing_a_layout_already_in_use_types_on_it_without_taking_the_others_off() {
        let mut app = fixture::app_with("de,us", ",", "");
        app.type_on(&app.in_use[1].id());
        assert_eq!(test_codes(&app.in_use), ["us", "de"]);
        assert_eq!(app.message.text(), "Now typing on English (US).");
    }

    #[test]
    fn the_switching_key_cycles_through_what_this_machine_offers() {
        let mut app = fixture::app();
        app.in_use = fixture::in_use(&app, "de,us", ",");
        assert_eq!(app.switch(), "");
        app.next_switch();
        assert_eq!(
            app.switch(),
            app.switches[1].option,
            "the next of the machine's own switching keys"
        );
        let first = app.switches[1].option.clone();
        app.next_switch();
        assert_ne!(app.switch(), first);
    }

    #[test]
    fn the_input_method_is_turned_on_and_off_through_the_desktop() {
        let mut app = fixture::app();
        app.input_method_installed = true;
        assert_eq!(app.input_method, None);
        assert_eq!(
            app.input_method_button(),
            ("Type with Fcitx5".to_owned(), true)
        );
        app.carry_out(Target::InputMethod);
        assert_eq!(app.input_method.as_deref(), Some(INPUT_METHOD_ENGINE));
        assert!(!app.message.is_trouble());
        assert!(
            app.message.text().contains("Super+Space"),
            "turning it on says how to switch: {}",
            app.message.text()
        );
        assert_eq!(
            app.input_method_button(),
            ("Stop using Fcitx5".to_owned(), true)
        );
        app.carry_out(Target::InputMethod);
        assert_eq!(app.input_method, None);
        assert!(!app.message.is_trouble());
    }

    #[test]
    fn a_machine_without_the_input_method_is_told_what_to_install() {
        let mut app = fixture::app();
        app.input_method_installed = false;
        let (label, enabled) = app.input_method_button();
        assert!(!enabled);
        assert!(label.contains("Install Fcitx5"), "{label}");
        app.carry_out(Target::InputMethod);
        assert_eq!(app.input_method, None, "a disabled button asks for nothing");
        app.hover = Some(Target::InputMethod);
        assert_eq!(app.hovered_button_state(), Some(ButtonState::Disabled));
    }

    #[test]
    fn an_input_method_chosen_without_the_engine_can_still_be_turned_off() {
        let mut app = fixture::app();
        app.input_method_installed = false;
        app.input_method = Some(INPUT_METHOD_ENGINE.to_owned());
        assert_eq!(
            app.input_method_button(),
            ("Stop using Fcitx5".to_owned(), true)
        );
    }

    #[test]
    fn withdrawing_the_choice_puts_the_desktops_own_keyboard_back() {
        let mut app = fixture::app_with("us", "", "");
        assert!(app.chosen);
        app.forget_the_choice();
        assert!(!app.chosen);
        assert_eq!(
            app.in_use.iter().map(InUse::code).collect::<Vec<_>>(),
            [fixture::DEFAULT_LAYOUT]
        );
        assert!(!app.message.is_trouble());
    }

    #[test]
    fn a_keyboard_this_machine_cannot_build_never_reaches_the_desktop() {
        let mut app = fixture::app();
        app.in_use = app.layouts_of("de", "");
        // No desktop answers in a test, so anything that got as far as asking
        // would fail with the desktop's own unreachable message instead.
        app.ask(Edit::Add(InUse {
            layout: "nosuchlayout".to_owned(),
            variant: String::new(),
            name: "Nowhere".to_owned(),
        }));
        assert!(app.message.is_trouble());
        assert!(
            app.message.text().contains("cannot build a keyboard"),
            "{}",
            app.message.text()
        );
    }
}

#[cfg(test)]
mod work_tests {
    use super::tests::{
        add_layout, assert_set_layout, controlled_lane, deliver, deliver_kb, test_codes,
    };
    use super::*;

    #[test]
    fn initial_query_does_not_wait_and_layout_intent_is_serialized() {
        let (work, sent) = controlled_lane();
        let mut app = App::new_with_work(Text::new().unwrap(), work);
        assert_eq!(sent.len(), 1);
        assert!(!app.poll());
        assert!(app.key(
            Key::Character,
            seeddesk_settings_ui::test_support::PLAIN,
            Some("German")
        ));
        assert_eq!(sent.len(), 1);
        assert!(deliver_kb(&mut app, &sent, 0, "de"));
        add_layout(&mut app, "us");
        add_layout(&mut app, "fr");
        let us = app.in_use[1].id();
        assert_eq!(us.layout, "us");
        app.remove(&us);
        assert_eq!(sent.len(), 2);
        assert_eq!(test_codes(&app.in_use), ["fr", "de"]);
        deliver_kb(&mut app, &sent, 1, "us,de");
        assert_eq!(sent.len(), 3);
        assert_set_layout(&sent, 2, "fr,de");
        assert_eq!(
            app.in_use[0].layout, "fr",
            "older reply cannot replace desired layouts"
        );
        deliver_kb(&mut app, &sent, 2, "fr,de");
        assert_eq!(
            app.foreground_work().unwrap().state,
            seeddesk_app_ui::inventory::WorkState::Succeeded
        );
    }

    #[test]
    fn a_failed_domain_request_is_visible_while_another_control_waits() {
        let (work, sent) = controlled_lane();
        let mut app = App::new_with_work(Text::new().unwrap(), work);
        deliver_kb(&mut app, &sent, 0, "de");
        app.work.submit(Job::Reset { through: 0 });
        app.work.submit(Job::InputMethod(Some("fixture".into())));
        deliver(&mut app, &sent, 1, Err("The layout was refused.".into()));
        sent.with_calls(|calls| assert!(matches!(calls[2].0, Job::InputMethod(_))));
        assert!(app.message.is_trouble());
        assert_eq!(app.message.text(), "The layout was refused.");
    }

    #[test]
    fn reset_and_engine_intent_keep_one_worker_and_disconnect_releases_it() {
        let mut app = super::super::fixture::app_with("us", "", "");
        let (work, sent) = controlled_lane();
        app.work = work;
        app.next_switch();
        app.forget_the_choice();
        app.input_method_installed = true;
        app.turn_input_method_over();
        app.turn_input_method_over();
        assert_eq!(sent.len(), 1);
        deliver(&mut app, &sent, 0, Err("older refusal".into()));
        sent.with_calls(|calls| assert!(matches!(calls[1].0, Job::Reset { .. })));
        assert_eq!(app.in_use[0].layout, "de");
        deliver_kb(&mut app, &sent, 1, "de");
        sent.with_calls(|calls| assert!(matches!(calls[2].0, Job::InputMethod(None))));
        sent.clear();
        app.poll();
        assert!(!app.work.busy());
        assert_eq!(
            app.foreground_work().unwrap().state,
            seeddesk_app_ui::inventory::WorkState::Failed
        );
    }
}

#[cfg(test)]
mod catalogue_press_tests {
    use super::*;
    use seeddesk_app_widgets::field_input::Host;
    fn query(app: &mut App, value: &str) {
        app.search.set(value);
        app.text_field_changed();
    }
    fn point(app: &App) -> (f64, f64) {
        let row = layout::compute(app).catalogue.rows[0];
        (f64::from(row.area.x + 20), f64::from(row.area.centre_y()))
    }
    #[test]
    fn catalogue_press_keeps_its_entry_until_the_latest_filter_is_applied() {
        for released_on_row in [true, false] {
            let mut app = super::super::fixture::app();
            query(&mut app, "English (US)");
            let held = app.matches[0];
            let (x, y) = point(&app);
            app.pointer_moved(x, y);
            app.press(x, y);
            query(&mut app, "French");
            query(&mut app, "German");
            assert_eq!(app.applied_query, "English (US)");
            assert_eq!(app.matches[0], held);
            assert_eq!(
                layout::compute(&app).target(x, y),
                Some(Target::Catalogue(held))
            );
            app.release(if released_on_row { x } else { -1.0 }, y);
            assert_eq!(
                app.in_use[0].layout,
                if released_on_row { "us" } else { "de" }
            );
            assert_eq!(app.applied_query, "German");
            assert_eq!(app.catalogue[app.matches[0]].layout, "de");
            assert!(!app.catalogue_queries.protected());
        }
    }
    #[test]
    fn enter_cancels_the_pointer_press_and_uses_the_fresh_catalogue_query() {
        let mut app = super::super::fixture::app();
        query(&mut app, "English (US)");
        let (x, y) = point(&app);
        app.press(x, y);
        query(&mut app, "French");
        assert!(app.key(Key::Enter, TextFieldModifiers::default(), None));
        assert_eq!(app.in_use[0].layout, "fr");
        app.release(x, y);
        assert_eq!(app.in_use[0].layout, "fr");
        query(&mut app, "English");
        let (x, y) = point(&app);
        app.press(x, y);
        query(&mut app, "no layout has this name 193857");
        app.key(Key::Enter, TextFieldModifiers::default(), None);
        assert!(app.matches.is_empty());
        assert_eq!(app.in_use[0].layout, "fr");
    }
    #[test]
    fn leaving_cancels_non_catalogue_and_shortcut_presses() {
        for shortcut in [false, true] {
            let mut app = super::super::fixture::app();
            app.resized(900, 1200);
            let area = if shortcut {
                app.shortcuts.open = true;
                app.shortcuts.rows = vec![super::super::shortcuts::Row {
                    application: "desktop:fixture".into(),
                    id: "action".into(),
                    description: "Fixture action".into(),
                    live: true,
                    ..super::super::shortcuts::Row::default()
                }];
                app.shortcuts.select(Some(0));
                super::super::shortcuts::layout(&app)
                    .controls
                    .into_iter()
                    .find(|c| matches!(c.target, Target::ShortcutAction(..)))
                    .unwrap()
                    .visible
            } else {
                layout::compute(&app).in_use.switch
            };
            let (x, y) = (f64::from(area.centre_x()), f64::from(area.centre_y()));
            let switching = app.switch().to_owned();
            app.press(x, y);
            assert!(app.pressed.is_some());
            assert_eq!(app.pressed_shortcut.is_some(), shortcut);
            assert!(app.pointer_left());
            assert!(app.pressed.is_none() && app.pressed_shortcut.is_none());
            app.release(x, y);
            assert_eq!(app.switch(), switching);
            assert!(app.shortcuts.work().is_none());
        }
    }
    #[test]
    fn leaving_and_tab_navigation_flush_the_filter_and_hover_never_holds_typing() {
        for leave in [true, false] {
            let mut app = super::super::fixture::app();
            query(&mut app, "English");
            let (x, y) = point(&app);
            app.pointer_moved(x, y);
            app.press(x, y);
            query(&mut app, "German");
            if leave {
                app.pointer_left();
            } else {
                // Choosing another of the page's tabs hides this one.
                app.cancel_catalogue_press();
            }
            assert_eq!(app.applied_query, "German");
            app.release(x, y);
            assert_eq!(app.in_use[0].layout, "de");
        }
        let mut app = super::super::fixture::app();
        let (x, y) = point(&app);
        app.pointer_moved(x, y);
        query(&mut app, "French");
        assert_eq!(app.applied_query, "French");
        assert_eq!(app.catalogue[app.matches[0]].layout, "fr");
    }
}

/// Two windows, and one window whose answers arrive while somebody is using
/// it: a change asked for is about one layout or one option, and stays about
/// that one whatever else changes meanwhile.
#[cfg(test)]
mod change_tests {
    use super::tests::{
        add_layout, assert_set_layout, controlled_lane as controlled, deliver, deliver_elsewhere,
        deliver_kb, test_codes as codes, test_settings as settings,
    };
    use super::*;
    use crate::keyboard::fixture;
    use crate::keyboard::KeyboardPage;
    use crate::page::{Page, Preclose};
    use seeddesk_settings_ui::test_support::{rect_centre as centre, ControlledLane};

    type Sent = ControlledLane<Job, Result<Answer, Failure>>;

    fn window_on(layout: &str) -> (App, Sent) {
        let (work, sent) = controlled();
        let mut app = App::new_with_work(Text::new().unwrap(), work);
        deliver_kb(&mut app, &sent, 0, layout);
        (app, sent)
    }

    #[test]
    fn a_layout_added_in_an_older_window_keeps_the_layout_another_window_added() {
        let mut first = fixture::app_with("us", "", "");
        let mut older = App::new(Text::new().unwrap());
        assert_eq!(codes(&older.in_use), ["us"]);
        add_layout(&mut first, "de");
        assert_eq!(codes(&first.in_use), ["de", "us"]);
        assert_eq!(
            codes(&older.in_use),
            ["us"],
            "the older window has not heard"
        );
        add_layout(&mut older, "fr");
        assert_eq!(codes(&older.in_use), ["fr", "de", "us"]);
        assert!(!older.saving());
        assert_eq!(older.message.text(), "Now typing on French.");
        let reader = App::new(Text::new().unwrap());
        assert_eq!(
            codes(&reader.in_use),
            ["fr", "de", "us"],
            "and that is what the desktop keeps"
        );
    }

    #[test]
    fn changing_only_the_switching_key_in_an_older_window_keeps_every_layout() {
        let mut first = fixture::app_with("de", "", "compose:ralt");
        let mut older = App::new(Text::new().unwrap());
        add_layout(&mut first, "us");
        older.next_switch();
        let reader = App::new(Text::new().unwrap());
        assert_eq!(codes(&reader.in_use), ["us", "de"]);
        assert_eq!(reader.options, format!("compose:ralt,{}", older.switch()));
        assert!(older.switch().starts_with("grp:"));
        assert_eq!(codes(&older.in_use), ["us", "de"]);
    }

    /// Queued edits behind an overtaken request are rebased onto the concurrent desktop answer and
    /// coalesced into a single request.
    #[test]
    fn changes_waiting_behind_an_overtaken_request_are_all_made_on_the_newer_keyboard() {
        let (mut app, sent) = window_on("de");
        add_layout(&mut app, "us");
        add_layout(&mut app, "fr");
        assert_eq!(sent.len(), 2, "one request at a time");
        assert_eq!(codes(&app.in_use), ["fr", "us", "de"]);
        assert!(app.saving());
        let elsewhere = settings("de,es");
        deliver_elsewhere(&mut app, &sent, 1, "de,es");
        assert_eq!(sent.len(), 3);
        sent.with_calls(|calls| {
            let Job::Set {
                expected, layout, ..
            } = &calls[2].0
            else {
                panic!("the changes must be asked for again");
            };
            assert_eq!(layout, "fr,us,de,es");
            assert_eq!(expected.as_ref(), &elsewhere.declaration());
        });
        assert_eq!(codes(&app.in_use), ["fr", "us", "de", "es"]);
        assert!(app.saving());
        deliver_kb(&mut app, &sent, 2, "fr,us,de,es");
        assert!(!app.saving());
        assert_eq!(app.message.text(), "Now typing on French.");
    }

    #[test]
    fn an_older_answer_never_replaces_a_newer_change() {
        let (mut app, sent) = window_on("de");
        app.keymap_changed(&fixture::keymap("de,us"));
        sent.with_calls(|calls| assert!(matches!(calls[1].0, Job::Query)));
        add_layout(&mut app, "fr");
        deliver_kb(&mut app, &sent, 1, "de,us");
        assert_eq!(codes(&app.in_use), ["fr", "de", "us"]);
        sent.with_calls(|calls| {
            assert!(
                matches!(&calls[2].0, Job::Set { layout, expected, .. } if layout == "fr,de,us" && expected.layout == "de,us")
            );
        });
    }

    /// A keymap that differs only in its options names the same layouts, and
    /// still means the keyboard changed. The same keymap again asks nothing.
    #[test]
    fn a_new_keymap_asks_the_desktop_once_and_the_same_one_never() {
        let (mut app, sent) = window_on("de");
        app.keymap_changed(&fixture::keymap("de"));
        assert_eq!(
            sent.len(),
            2,
            "even the first keymap may postdate the opening query"
        );
        app.keymap_changed(&fixture::keymap("de"));
        assert_eq!(sent.len(), 2);
        assert!(app.work.queued.is_empty());
        deliver_kb(&mut app, &sent, 1, "de");
        let with_compose = fixture::keymap_full("de", "", "compose:ralt");
        assert!(!app.keymap_changed(&with_compose), "the same layouts");
        app.keymap_changed(&fixture::keymap("de,us"));
        assert_eq!(
            sent.len(),
            3,
            "one physical query while the newer observation waits"
        );
        assert_eq!(
            app.work.queued.len(),
            1,
            "only the newest pending query is retained"
        );
        sent.with_calls(|calls| assert!(matches!(calls[2].0, Job::Query)));
        deliver(
            &mut app,
            &sent,
            2,
            Ok(Answer::Keyboard(Settings {
                options: "compose:ralt".into(),
                ..settings("de")
            })),
        );
        assert_eq!(sent.len(), 4);
        sent.with_calls(|calls| assert!(matches!(calls[3].0, Job::Query)));
        deliver_kb(&mut app, &sent, 3, "de,us");
        app.keymap_changed(&fixture::keymap("de,us"));
        assert_eq!(sent.len(), 4, "a settled identical keymap asks nothing");
    }

    #[test]
    fn the_first_keymap_refreshes_a_declaration_changed_after_the_opening_reply() {
        let (mut app, sent) = window_on("de");
        assert_eq!(codes(&app.in_use), ["de"]);
        // Another window added US after the opening query was answered but
        // before this window received any seat keymap.
        app.keymap_changed(&fixture::keymap("de,us"));
        sent.with_calls(|calls| assert!(matches!(calls[1].0, Job::Query)));
        deliver_kb(&mut app, &sent, 1, "de,us");
        assert_eq!(codes(&app.in_use), ["de", "us"]);
        assert_eq!(app.confirmed.as_ref().unwrap().layout, "de,us");
        assert_eq!(sent.len(), 2, "observing a keymap never sends a mutation");
    }

    #[test]
    fn a_fifth_layout_after_another_windows_change_refuses_only_that_layout() {
        let (mut app, sent) = window_on("de");
        add_layout(&mut app, "us");
        deliver_elsewhere(&mut app, &sent, 1, "de,es,it,pt");
        assert_eq!(sent.len(), 2, "nothing more is asked for");
        assert!(app.message.is_trouble());
        assert!(app.message.text().contains("Take one off"));
        assert_eq!(codes(&app.in_use), ["de", "es", "it", "pt"]);
        assert!(!app.saving());
    }

    #[test]
    fn the_last_layout_chosen_to_type_on_is_the_one_typed_on() {
        let (mut app, sent) = window_on("de,us");
        app.carry_out(Target::Switch);
        add_layout(&mut app, "fr");
        let us = app.in_use.iter().find(|l| l.layout == "us").unwrap().id();
        let fr = app.in_use.iter().find(|l| l.layout == "fr").unwrap().id();
        app.type_on(&us);
        app.type_on(&fr);
        assert_eq!(codes(&app.in_use), ["fr", "us", "de"]);
        deliver_elsewhere(&mut app, &sent, 1, "de,us,es");
        assert_set_layout(&sent, 2, "fr,us,de,es");
    }

    /// Defers reverting rows on failure while a row is held, and applies release to the layout
    /// originally pressed rather than the shifted index.
    #[test]
    fn a_held_row_acts_on_the_layout_it_showed_when_an_earlier_change_fails() {
        for remove in [true, false] {
            let (mut app, sent) = window_on("de,us");
            add_layout(&mut app, "fr");
            assert_eq!(codes(&app.in_use), ["fr", "de", "us"]);
            let row = layout::compute(&app).in_use.rows[1];
            let (x, y) = centre(if remove { row.remove } else { row.area });
            app.pointer_moved(x, y);
            assert!(app.press(x, y));
            deliver(&mut app, &sent, 1, Err("French cannot be added.".into()));
            assert_eq!(app.message.text(), "French cannot be added.");
            assert_eq!(
                codes(&app.in_use),
                ["fr", "de", "us"],
                "rows stand still while one is held"
            );
            assert!(
                !app.in_use_available(0),
                "French is no longer there to press"
            );
            assert!(app.in_use_available(1) && app.in_use_removable(1));
            app.release(x, y);
            if remove {
                assert_eq!(sent.len(), 3);
                assert_set_layout(&sent, 2, "us");
                assert_eq!(codes(&app.in_use), ["us"]);
            } else {
                assert_eq!(
                    sent.len(),
                    2,
                    "German is already first, so nothing is asked for and US is not promoted"
                );
                assert_eq!(codes(&app.in_use), ["fr", "de", "us"], "still pointed at");
                assert!(app.pointer_left());
                assert_eq!(codes(&app.in_use), ["de", "us"]);
            }
        }
    }

    #[test]
    fn a_held_row_whose_layout_went_away_does_nothing() {
        let (mut app, sent) = window_on("de,us");
        add_layout(&mut app, "fr");
        let row = layout::compute(&app).in_use.rows[0];
        let (x, y) = centre(row.remove);
        app.pointer_moved(x, y);
        app.press(x, y);
        deliver(&mut app, &sent, 1, Err("French cannot be added.".into()));
        app.hover = Some(Target::Remove(0));
        assert_eq!(app.hovered_button_state(), Some(ButtonState::Disabled));
        let inspected = crate::keyboard::inspect::payload(&app, x, y).unwrap();
        let remove = inspected.nodes.last().unwrap();
        assert_eq!(remove.role, "button");
        assert!(remove.label.contains("French"), "{}", remove.label);
        assert!(!remove.interactive, "inspection says it cannot be pressed");
        app.release(x, y);
        assert_eq!(sent.len(), 2, "nothing is asked for");
        app.pointer_left();
        assert_eq!(codes(&app.in_use), ["de", "us"]);
    }

    #[test]
    fn answers_wait_while_the_rows_are_pointed_at() {
        let (mut app, sent) = window_on("de,us");
        let row = layout::compute(&app).in_use.rows[0];
        let (x, y) = centre(row.area);
        app.pointer_moved(x, y);
        app.keymap_changed(&fixture::keymap("us"));
        deliver_kb(&mut app, &sent, 1, "us,de");
        assert_eq!(codes(&app.in_use), ["de", "us"]);
        assert!(app.in_use_available(0) && app.in_use_available(1));
        let switch = layout::compute(&app).in_use.switch;
        let (x, y) = centre(switch);
        assert!(app.pointer_moved(x, y));
        assert_eq!(codes(&app.in_use), ["us", "de"]);
    }

    #[test]
    fn closing_waits_for_layout_and_input_method_changes_still_to_be_sent() {
        let (app, sent) = window_on("de");
        let mut page = KeyboardPage::from_test_app(app);
        assert!(matches!(page.preclose(), Preclose::Clean));
        add_layout(page.test_app(), "us");
        add_layout(page.test_app(), "fr");
        page.test_app().input_method_installed = true;
        page.test_app().carry_out(Target::InputMethod);
        assert!(matches!(page.preclose(), Preclose::Saving(_)));
        deliver_kb(page.test_app(), &sent, 1, "us,de");
        assert!(matches!(page.preclose(), Preclose::Saving(_)));
        assert_set_layout(&sent, 2, "fr,us,de");
        deliver_kb(page.test_app(), &sent, 2, "fr,us,de");
        assert!(
            matches!(page.preclose(), Preclose::Saving(_)),
            "the input method is still on its way"
        );
        sent.with_calls(|calls| assert!(matches!(calls[3].0, Job::InputMethod(Some(_)))));
        deliver(
            page.test_app(),
            &sent,
            3,
            Ok(Answer::Keyboard(Settings {
                input_method: Some(INPUT_METHOD_ENGINE.into()),
                ..settings("fr,us,de")
            })),
        );
        assert!(matches!(page.preclose(), Preclose::Clean));
    }

    /// A failed change is asked about on close: Save sends it again, Don't
    /// save lets it go. A read that is still on its way keeps nothing open.
    #[test]
    fn a_failed_change_is_kept_for_the_close_question() {
        let (work, sent) = controlled();
        let app = App::new_with_work(Text::new().unwrap(), work);
        let mut page = KeyboardPage::from_test_app(app);
        assert!(
            matches!(page.preclose(), Preclose::Clean),
            "a slow read alone does not keep the window open"
        );
        deliver_kb(page.test_app(), &sent, 0, "de");
        add_layout(page.test_app(), "us");
        deliver(
            page.test_app(),
            &sent,
            1,
            Err("SeedDesk could not be reached.".into()),
        );
        assert_eq!(codes(&page.test_app().in_use), ["de"]);
        assert!(matches!(page.preclose(), Preclose::Unsaved(_)));
        page.save_before_close();
        assert!(matches!(page.preclose(), Preclose::Saving(_)));
        assert_set_layout(&sent, 2, "us,de");
        deliver(
            page.test_app(),
            &sent,
            2,
            Err("SeedDesk could not be reached.".into()),
        );
        assert!(matches!(page.preclose(), Preclose::Unsaved(_)));
        page.discard_before_close();
        assert!(matches!(page.preclose(), Preclose::Clean));
        assert_eq!(sent.len(), 3, "letting go sends nothing");

        page.test_app().input_method_installed = true;
        page.test_app().carry_out(Target::InputMethod);
        deliver(
            page.test_app(),
            &sent,
            3,
            Err("SeedDesk could not be reached.".into()),
        );
        assert_eq!(page.test_app().input_method, None);
        assert!(matches!(page.preclose(), Preclose::Unsaved(_)));
        page.save_before_close();
        sent.with_calls(|calls| assert!(matches!(calls[4].0, Job::InputMethod(Some(_)))));
        deliver(
            page.test_app(),
            &sent,
            4,
            Ok(Answer::Keyboard(Settings {
                input_method: Some(INPUT_METHOD_ENGINE.into()),
                ..settings("de")
            })),
        );
        assert!(matches!(page.preclose(), Preclose::Clean));
    }

    #[test]
    fn a_newer_change_lets_a_failed_one_go() {
        let (mut app, sent) = window_on("de");
        add_layout(&mut app, "us");
        deliver(&mut app, &sent, 1, Err("English cannot be added.".into()));
        assert!(app.has_unsaved());
        add_layout(&mut app, "fr");
        assert!(!app.has_unsaved());
        assert_set_layout(&sent, 2, "fr,de");
    }
}
