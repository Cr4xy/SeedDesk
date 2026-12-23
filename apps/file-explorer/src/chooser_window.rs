//! Hosts portal and Mutator file/folder requests inside File Explorer's own `Explorer` window via
//! `crate::portal_chooser`, adding only the caller header and extra choice strip. Request kind
//! constrains only what may be answered, never what the browser can do.

use seeddesk_app_file_browser::widget_source;
use std::path::{Path, PathBuf};

use seeddesk_app_file_browser::app::WindowClipboard;
use seeddesk_app_file_browser::canvas::Canvas;
use seeddesk_app_file_browser::chooser::{
    self, Chooser, Chosen, Clipboard, Outcome, Purpose, Target,
};
use seeddesk_app_file_browser::combobox::{self, Combobox, List, Response};
use seeddesk_app_file_browser::commands::Table;
use seeddesk_app_file_browser::controls;
use seeddesk_app_file_browser::files;
use seeddesk_app_file_browser::frames::Damage;
use seeddesk_app_file_browser::geom::Rect;
use seeddesk_app_file_browser::keys::Key;
use seeddesk_app_file_browser::shell::{
    self, calloop, CursorShape, Desk, PointerEvent, PointerEventKind, WindowId, BTN_EXTRA,
    BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, BTN_SIDE,
};
#[cfg(test)]
use seeddesk_app_file_browser::split_pane;
use seeddesk_app_file_browser::text::{Align, Text};
use seeddesk_app_file_browser::theme;
use seeddesk_app_file_browser::widget::{
    build_id, Hierarchy, WidgetInspectionPayload, WidgetSource,
};
use seeddesk_app_ui::clipboard::SharedContentRetirement;
use seeddesk_ui::{ButtonState, TextFieldModifiers};

use crate::portal_chooser::{self, Asking, Choice, Question};
use crate::{Browser, Explorer};

const HEADER_DEFINITION: WidgetSource = widget_source!(Definition);
const CHOICES_DEFINITION: WidgetSource = widget_source!(Definition);
const CHROME_DRAW: WidgetSource = widget_source!(Draw);
const CHOICE_ACTION: WidgetSource = widget_source!(Action);

fn header_height() -> i32 {
    seeddesk_ui::appearance::metric(30)
}

fn choice_width() -> i32 {
    seeddesk_ui::appearance::metric(210)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ChoiceArea {
    /// Option list's prefix label rect; empty for a yes-or-no choice, whose text lives inside
    /// `control`.
    label: Rect,
    /// What is pressed: a list's field, or a yes-or-no's box with its words.
    control: Rect,
}

struct Chrome {
    window: Rect,
    header: Rect,
    panel: Rect,
    choices: Vec<ChoiceArea>,
    body: Rect,
    bar: seeddesk_app_file_browser::scrollbar::Scrollbar,
    extent: seeddesk_app_file_browser::scroll_view::Extent,
}

impl Chrome {
    /// The part of a question's area that shows.
    fn shown(&self, area: Rect) -> Rect {
        area.intersect(self.body)
    }

    fn shows_whole(&self, index: usize) -> bool {
        self.choices.get(index).is_some_and(|choice| {
            !choice.control.is_empty() && self.shown(choice.control) == choice.control
        })
    }
}

fn choices_across(width: i32) -> usize {
    usize::try_from(
        ((width - theme::role_padding() * 2) / (choice_width() + theme::role_gap())).max(1),
    )
    .unwrap_or(1)
}
fn choice_stride() -> i32 {
    theme::button_height() + theme::role_gap()
}
fn choice_rows_height(count: usize, across: usize) -> i32 {
    if count == 0 {
        0
    } else {
        i32::try_from(count.div_ceil(across)).unwrap_or(i32::MAX) * choice_stride()
            + theme::role_gap()
    }
}

#[cfg(test)]
fn chrome(width: i32, height: i32, choices: &[Choice]) -> Chrome {
    let mut question = tests::question(Asking::OpenFile);
    question.choices = choices.to_vec();
    let chooser = panel_for(
        &question,
        Text::new().unwrap(),
        None,
        &crate::Kept::default(),
    );
    let mut answer = Answering::new(question, String::new(), chooser);
    answer.resized(width, height);
    answer.chrome()
}

fn chrome_for(answer: &Answering) -> Chrome {
    use seeddesk_app_file_browser::scroll_view::Extent;
    let window = Rect::new(0, 0, answer.width, answer.height);
    let (header, panel) = window.split_top(header_height());
    let layout = answer.chooser.layout();
    let body = layout.body;
    let across = choices_across(body.width);
    let browser_height = answer.body_browser_height;
    let content = browser_height + choice_rows_height(answer.question.choices.len(), across);
    let extent = Extent::new(content.max(0) as usize, body.height.max(0) as usize);
    let track = Rect::new(
        body.right(),
        body.y,
        (panel.right() - body.right()).max(0),
        body.height,
    );
    let bar = answer.strip.view.bar(track, extent);
    let strip = body.inset_xy(theme::role_padding(), 0);
    let each = ((strip.width - (across.saturating_sub(1) as i32) * theme::role_gap())
        / across as i32)
        .max(1);
    let choices = answer
        .question
        .choices
        .iter()
        .enumerate()
        .map(|(index, choice)| {
            let cell = Rect::new(
                strip.x + (index % across) as i32 * (each + theme::role_gap()),
                body.y
                    + browser_height
                    + theme::role_gap()
                    + (index / across) as i32 * choice_stride()
                    - answer.strip.view.pixels(),
                each,
                theme::button_height(),
            );
            // A row scrolled half out is drawn and pressed where it shows.
            if cell.intersect(body).is_empty() {
                return ChoiceArea {
                    label: Rect::EMPTY,
                    control: Rect::EMPTY,
                };
            }
            if choice.is_yes_or_no() {
                ChoiceArea {
                    label: Rect::EMPTY,
                    control: cell,
                }
            } else {
                let (label, rest) = cell.split_left(cell.width * 2 / 5);
                let (_, control) = rest.split_left(theme::role_gap());
                ChoiceArea { label, control }
            }
        })
        .collect();
    Chrome {
        window,
        header,
        panel,
        choices,
        body,
        bar,
        extent,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hit {
    Control(usize),
    Option(usize),
    List,
    /// The bar that scrolls the files and the questions, which the window
    /// takes hold of rather than the strip.
    Bar,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Press {
    Hit(Hit),
    /// Anywhere off a list that was open. The press closed it and does
    /// nothing else, so a list is put away without pressing what is behind.
    Dismissal,
}

/// Extra-questions strip state; holds one `Combobox` per choice, though only option-list choices
/// ever open.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Strip {
    /// Index of the strip question holding keyboard focus when focus has left the panel (entered
    /// and cycled via Tab).
    focused: Option<usize>,
    pressed: Option<Press>,
    lists: Vec<Combobox>,
    wheels: Vec<seeddesk_app_file_browser::scroll_view::ScrollView>,
    wheel_target: Option<usize>,
    view: seeddesk_app_file_browser::scroll_view::ScrollView,
    reveal: bool,
}

impl Strip {
    fn new(count: usize) -> Self {
        Self {
            focused: None,
            pressed: None,
            lists: vec![Combobox::new(); count],
            wheels: vec![seeddesk_app_file_browser::scroll_view::ScrollView::new(); count],
            wheel_target: None,
            view: seeddesk_app_file_browser::scroll_view::ScrollView::new(),
            reveal: false,
        }
    }

    fn has_keys(&self) -> bool {
        self.focused.is_some() || self.lists.iter().any(Combobox::is_open)
    }

    fn open_list(&self, chrome: &Chrome, choices: &[Choice]) -> Option<(usize, List)> {
        let index = self.lists.iter().position(Combobox::is_open)?;
        let field = chrome.choices.get(index)?.control;
        if field.is_empty() {
            return None;
        }
        let count = choices.get(index)?.options.len();
        Some((
            index,
            combobox::list(&self.lists[index], field, count, chrome.window),
        ))
    }

    /// What stands at one point. An open list stands in front of everything
    /// else in the window.
    fn at(&self, chrome: &Chrome, choices: &[Choice], x: f64, y: f64) -> Option<Hit> {
        if let Some((_, list)) = self.open_list(chrome, choices) {
            if let Some(option) = list.option_at(x, y) {
                return Some(Hit::Option(option));
            }
            if list.frame.holds(x, y) {
                return Some(Hit::List);
            }
        }
        chrome
            .choices
            .iter()
            .take(choices.len())
            .position(|area| chrome.shown(area.control).holds(x, y))
            .map(Hit::Control)
    }

    fn close(&mut self) -> bool {
        self.wheel_target = None;
        for view in &mut self.wheels {
            view.reset_wheel();
        }
        self.lists
            .iter_mut()
            .fold(false, |closed, list| list.close() | closed)
    }

    fn open(&mut self, index: usize, chrome: &Chrome, choices: &[Choice]) {
        self.close();
        let (Some(choice), Some(area)) = (choices.get(index), chrome.choices.get(index)) else {
            return;
        };
        let Some(list) = self.lists.get_mut(index) else {
            return;
        };
        let count = choice.options.len();
        // How far the list scrolls to show the chosen option depends on how
        // many rows it has room for, which is known once it stands somewhere.
        list.open(choice.selected_index(), count, count);
        let rows = combobox::list(list, area.control, count, chrome.window).rows;
        list.open(choice.selected_index(), count, rows);
    }

    fn activate(&mut self, index: usize, chrome: &Chrome, choices: &mut [Choice]) {
        let was_open = self.lists.get(index).is_some_and(Combobox::is_open);
        self.close();
        self.focused = Some(index);
        let Some(choice) = choices.get_mut(index) else {
            return;
        };
        if choice.is_yes_or_no() {
            choice.advance();
        } else if !was_open {
            self.open(index, chrome, choices);
        }
    }

    /// Tab, or Shift+Tab, on one of these questions: to the next of them, or
    /// off their end. Whether one of them still has the keys.
    fn step_by_tab(&mut self, backwards: bool) -> bool {
        self.close();
        self.focused = self.focused.and_then(|at| {
            if backwards {
                at.checked_sub(1)
            } else {
                Some(at + 1).filter(|next| *next < self.lists.len())
            }
        });
        self.focused.is_some()
    }

    /// Tab, or Shift+Tab, comes to these questions from beside them.
    fn enter_by_tab(&mut self, backwards: bool) {
        let last = self.lists.len().checked_sub(1);
        self.focused = last.map(|last| if backwards { last } else { 0 });
    }

    /// Handles a key for the strip, returning whether it was consumed. When a list is open,
    /// non-list keys close it and fall through; Enter and Escape are deliberately left unhandled
    /// outside an open list so they confirm or dismiss the window everywhere, and Tab so that it
    /// walks on through the rest of the window.
    fn key(
        &mut self,
        choices: &mut [Choice],
        chrome: &Chrome,
        key: Key,
        typed: Option<&str>,
    ) -> bool {
        if let Some((index, list)) = self.open_list(chrome, choices) {
            if let Some(meant) = combobox::key(key, typed) {
                if let Response::Chosen(option) =
                    self.lists[index].key(meant, list.count(), list.rows)
                {
                    if let Some(choice) = choices.get_mut(index) {
                        choice.select(option);
                    }
                }
                return true;
            }
            self.close();
        }
        let Some(at) = self.focused else {
            return false;
        };
        let Some(choice) = choices.get_mut(at) else {
            self.focused = None;
            return false;
        };
        match key {
            Key::Right | Key::Down => choice.advance(),
            Key::Left | Key::Up => choice.retreat(),
            Key::Character if typed == Some(" ") => self.activate(at, chrome, choices),
            _ => return false,
        }
        true
    }

    fn press(&mut self, chrome: &Chrome, choices: &[Choice], x: f64, y: f64) -> bool {
        let open = self.lists.iter().any(Combobox::is_open);
        match self.at(chrome, choices, x, y) {
            Some(hit) => {
                if let Hit::Control(index) = hit {
                    self.focused = Some(index);
                }
                self.pressed = Some(Press::Hit(hit));
                true
            }
            None if open => {
                self.close();
                self.pressed = Some(Press::Dismissal);
                true
            }
            None => {
                self.focused = None;
                false
            }
        }
    }

    /// Ends a strip-owned press, activating only if released over the same target it went down on.
    fn release(&mut self, chrome: &Chrome, choices: &mut [Choice], x: f64, y: f64) -> bool {
        let Some(pressed) = self.pressed.take() else {
            return false;
        };
        let here = self.at(chrome, choices, x, y);
        match pressed {
            Press::Hit(Hit::Control(index)) if here == Some(Hit::Control(index)) => {
                self.activate(index, chrome, choices);
            }
            Press::Hit(Hit::Option(option)) if here == Some(Hit::Option(option)) => {
                if let Some((index, _)) = self.open_list(chrome, choices) {
                    if let Some(choice) = choices.get_mut(index) {
                        choice.select(option);
                    }
                }
                self.close();
            }
            _ => {}
        }
        true
    }

    fn pointed(&mut self, chrome: &Chrome, choices: &[Choice], x: f64, y: f64) -> bool {
        let Some((index, list)) = self.open_list(chrome, choices) else {
            return false;
        };
        list.option_at(x, y)
            .is_some_and(|option| self.lists[index].highlight(option, list.count()))
    }

    fn wheel(
        &mut self,
        chrome: &Chrome,
        choices: &[Choice],
        pointer: Option<(i32, i32)>,
        wheel: seeddesk_app_file_browser::scroll_view::Wheel,
    ) -> bool {
        let destination = self.open_list(chrome, choices).filter(|(_, list)| {
            pointer.is_some_and(|(x, y)| list.frame.holds(f64::from(x), f64::from(y)))
        });
        let target = destination.as_ref().map(|(index, _)| *index);
        if self.wheel_target != target {
            for view in &mut self.wheels {
                view.reset_wheel();
            }
            self.wheel_target = target;
        }
        let Some((index, list)) = destination else {
            return false;
        };
        let view = &mut self.wheels[index];
        let extent = seeddesk_app_file_browser::scroll_view::Extent::new(list.count(), list.rows);
        if view.offset() != list.first {
            view.set(list.first, extent);
        }
        let height = list
            .option(list.first)
            .map_or(theme::row_height(), |row| row.height);
        view.wheel(wheel, 3, f64::from(height), extent);
        self.lists[index].scroll(
            view.offset() as isize - list.first as isize,
            list.count(),
            list.rows,
        );
        true
    }
}

/// Paints the choice strip and any open dropdown list above everything else; draws the strip
/// disabled while the panel's replace confirmation is active.
fn paint_choices(
    canvas: &mut Canvas,
    text: &Text,
    choices: &[Choice],
    chrome: &Chrome,
    strip: &Strip,
    hovered: Option<Hit>,
    enabled: bool,
) {
    canvas.clipped(chrome.body, |canvas| {
        paint_choice_rows(canvas, text, choices, chrome, strip, hovered, enabled);
    });
    chrome.bar.paint(
        canvas,
        strip.view.look(
            seeddesk_app_file_browser::scrollbar::Look::standard(),
            enabled && hovered == Some(Hit::Bar),
        ),
    );
    if !enabled {
        return;
    }
    if let Some((index, list)) = strip.open_list(chrome, choices) {
        let Some(choice) = choices.get(index) else {
            return;
        };
        combobox::options(
            canvas,
            text,
            &list,
            |option| choice.options.get(option).map(|(_, label)| label.as_str()),
            strip.lists[index].highlighted(),
            choice.selected_index(),
        );
    }
}

fn paint_choice_rows(
    canvas: &mut Canvas,
    text: &Text,
    choices: &[Choice],
    chrome: &Chrome,
    strip: &Strip,
    hovered: Option<Hit>,
    enabled: bool,
) {
    for (index, (choice, area)) in choices.iter().zip(&chrome.choices).enumerate() {
        if area.control.is_empty() {
            continue;
        }
        let focused = enabled && strip.focused == Some(index);
        let hovered = enabled && hovered == Some(Hit::Control(index));
        let pressed = enabled && strip.pressed == Some(Press::Hit(Hit::Control(index)));
        if choice.is_yes_or_no() {
            controls::styled_check_box(
                canvas,
                text,
                area.control,
                &choice.label,
                choice.is_yes(),
                ButtonState::from_pointer(enabled, hovered, pressed),
                &controls::CheckBoxStyle::standard().focused(focused),
            );
            continue;
        }
        text.draw_in(
            canvas,
            area.label,
            Align::Left,
            &choice.label,
            theme::text_size(),
            theme::role_text_muted(),
        );
        combobox::field(
            canvas,
            text,
            area.control,
            choice.selected_label(),
            combobox::Look {
                enabled,
                hovered,
                pressed,
                open: strip.lists.get(index).is_some_and(Combobox::is_open),
                focused,
            },
            &controls::FieldStyle::standard(),
        );
    }
}

fn choice_label(choice: &Choice) -> String {
    format!("{}: {}", choice.label, choice.selected_label())
}

/// Opens the chooser window for `ticket` (the exact environment token identifying the request) and
/// runs until answered or closed. Fails if the desktop retired the request or Wayland, fonts, or
/// frame setup fails.
pub fn run(ticket: &str, start: Option<&Path>) -> Result<(), Box<dyn std::error::Error>> {
    // Asked before a surface exists: a request the desktop has already retired
    // must not flash a window up on the way to closing it again.
    let question = portal_chooser::claim(ticket)?;
    let chooser = panel_for(&question, Text::new()?, start, &crate::Kept::of_session());
    let mut answering = Answering::new(question, ticket.to_owned(), chooser);
    let (width, height) = answering.opening_size();
    // Uses File Explorer's own app identity so the taskbar and window switcher treat this dialog as
    // File Explorer.
    let window = shell::Window::new(answering.question.title.clone(), width, height)
        .minimum(theme::MINIMUM_WIDTH, theme::MINIMUM_HEIGHT);
    let workers = seeddesk_app_file_browser::owned_work::RunWorkers::default();
    answering.executor = TerminalExecutor::Threads(workers.clone());
    let result = shell::run(
        seeddesk_app_ui::this_application!(),
        window,
        move |desk: &mut Desk<Explorer>, window| {
            answering.resized(width, height);
            Explorer::start(desk, window, Browser::Answering(Box::new(answering)))
        },
    );
    // The window is gone before any finite IPC worker is joined.
    workers.finish();
    result
}

/// Builds the chooser `Panel` around `crate::browser` (keeping the user's sidebar state); the
/// request kind constrains only what can be answered, never browser capabilities.
fn panel_for(question: &Question, text: Text, start: Option<&Path>, kept: &crate::Kept) -> Chooser {
    let home = seeddesk_app_file_browser::places::home();
    let asked = question.folder_path();
    // Validation belongs to the browser's listing worker. A stalled mount
    // must not delay creating the chooser window.
    let directory = [
        (!asked.as_os_str().is_empty()).then_some(asked.as_path()),
        start,
    ]
    .into_iter()
    .flatten()
    .next()
    .map_or_else(|| home.clone(), Path::to_path_buf);
    let purpose = match question.asking {
        Asking::OpenFile => Purpose::Open,
        Asking::SaveFile => Purpose::Save,
        Asking::OpenFolder | Asking::SaveFiles => Purpose::Folder,
    };
    let proposed = directory.clone();
    let browser = crate::browser(text, home, directory, kept);
    let mut chooser = Chooser::in_window(browser, purpose);
    if question.confirm_broad_folder && question.asking == Asking::OpenFolder {
        use std::os::unix::ffi::OsStringExt;
        chooser.ask_before_sharing(proposed);
        chooser.defer_to_protected_card(
            question
                .seeddesk_places
                .iter()
                .cloned()
                .map(|bytes| PathBuf::from(std::ffi::OsString::from_vec(bytes)))
                .collect(),
            question
                .kept_places
                .iter()
                .cloned()
                .map(|bytes| PathBuf::from(std::ffi::OsString::from_vec(bytes)))
                .collect(),
        );
    }
    if question.asking == Asking::SaveFiles {
        use std::os::unix::ffi::OsStringExt;
        chooser.check_replacements_when_choosing_folder(
            question
                .save_files
                .iter()
                .cloned()
                .map(std::ffi::OsString::from_vec)
                .collect(),
        );
    }
    // There is no app behind this panel to keep visible: the window is the
    // question.
    chooser.fill_the_window();
    chooser.call_it(question.title.clone(), question.accept.clone());
    if purpose.names_a_folder() {
        chooser.offer(vec![files::Filter::only_folders()]);
    } else if !question.filters.is_empty() {
        chooser.offer(
            question
                .filters
                .iter()
                .map(|filter| {
                    files::Filter::offering(
                        filter.label.clone(),
                        filter
                            .rules
                            .iter()
                            .map(|(kind, pattern)| {
                                if *kind == 0 {
                                    seeddesk_ui::file_chooser::FilterRule::Glob(pattern.clone())
                                } else {
                                    seeddesk_ui::file_chooser::FilterRule::MimeType(pattern.clone())
                                }
                            })
                            .collect(),
                    )
                })
                .collect(),
        );
        chooser.use_filter(question.active_filter);
    }
    if purpose.names_a_file() && !question.name.is_empty() {
        chooser.suggest(&question.name);
    }
    for place in &question.places {
        chooser.offer_place(chooser::Place {
            label: place.label.clone(),
            when_empty: place.when_empty.clone(),
            items: place
                .items
                .iter()
                .map(|item| chooser::Item {
                    id: item.id.clone(),
                    label: item.label.clone(),
                    detail: item.detail.clone(),
                })
                .collect(),
        });
    }
    for source in &question.place_sources {
        if let Some(place) = question.places.get(source.place) {
            chooser.set_place_status(&place.label, source.status.clone(), source.retry);
            chooser.set_place_busy(&place.label, source.busy);
        }
    }
    // `answer_several` restricts only whether multiple items can be submitted as the answer (never
    // for Save); multi-selection in the browser stays enabled for copy and Trash.
    chooser.answer_several(
        question.multiple && matches!(question.asking, Asking::OpenFile | Asking::OpenFolder),
    );
    chooser
}

/// Snapshots the pending overwrite confirmation `(answer, replaced_files)` before input so an
/// approved overwrite is reported explicitly rather than guessed from disk state.
fn asked(chooser: &Chooser) -> Option<(PathBuf, Vec<PathBuf>)> {
    chooser
        .replacing()
        .map(|answer| (answer.to_path_buf(), chooser.replacing_files().to_vec()))
}

/// Where the question's own commands start among the window's, after every
/// one the browser has.
const QUESTION_COMMANDS: u32 = 10_000;

fn command_number(target: Target) -> Option<u32> {
    let place = |index: usize| u32::try_from(index).ok().filter(|index| *index < 100);
    match target {
        Target::Confirm => Some(QUESTION_COMMANDS),
        Target::Cancel => Some(QUESTION_COMMANDS + 1),
        Target::PlaceRetry => Some(QUESTION_COMMANDS + 2),
        Target::PlaceCopy => Some(QUESTION_COMMANDS + 3),
        Target::Place(index) => place(index).map(|index| QUESTION_COMMANDS + 100 + index),
        Target::Filter(index) => place(index).map(|index| QUESTION_COMMANDS + 200 + index),
        Target::Browser
        | Target::Item(_)
        | Target::PlaceScrollbar
        | Target::NameField
        | Target::FilterBox
        | Target::FilterOption(_)
        | Target::FilterList
        | Target::Scrim => None,
    }
}

fn command_target(number: u32) -> Option<Target> {
    let index = |offset: u32| usize::try_from(number - QUESTION_COMMANDS - offset).ok();
    match number.checked_sub(QUESTION_COMMANDS)? {
        0 => Some(Target::Confirm),
        1 => Some(Target::Cancel),
        2 => Some(Target::PlaceRetry),
        3 => Some(Target::PlaceCopy),
        100..=199 => index(100).map(Target::Place),
        200..=299 => index(200).map(Target::Filter),
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Terminal {
    ChoosePaths {
        ticket: String,
        paths: Vec<PathBuf>,
        fallback: PathBuf,
        choices: Vec<(String, String)>,
        filter: usize,
        replacing: Vec<PathBuf>,
        receipt_kind: Option<seeddesk_app_file_browser::file_question::SelectionKind>,
    },
    Choose {
        ticket: String,
        paths: Vec<Vec<u8>>,
        choices: Vec<(String, String)>,
        filter: usize,
        replacing: Vec<Vec<u8>>,
        receipt_kind: Option<seeddesk_app_file_browser::file_question::SelectionKind>,
    },
    Item {
        ticket: String,
        place: usize,
        id: String,
    },
    Cancel {
        ticket: String,
    },
}

impl Terminal {
    /// Encode on the answer worker, preserving the chooser's displayed order.
    fn prepare(self) -> Self {
        match self {
            Self::ChoosePaths {
                ticket,
                paths,
                fallback,
                choices,
                filter,
                replacing,
                receipt_kind,
            } => {
                let mut encoded = paths
                    .iter()
                    .filter_map(|path| path_bytes(path))
                    .collect::<Vec<_>>();
                if encoded.is_empty() {
                    encoded.extend(path_bytes(&fallback));
                }
                Self::Choose {
                    ticket,
                    paths: encoded,
                    choices,
                    filter,
                    replacing: replacing
                        .iter()
                        .filter_map(|path| path_bytes(path))
                        .collect(),
                    receipt_kind,
                }
            }
            prepared => prepared,
        }
    }

    fn run(&self) -> Result<(), portal_chooser::Failure> {
        match self {
            Self::ChoosePaths { .. } => unreachable!("paths are prepared on the answer worker"),
            Self::Choose {
                ticket,
                paths,
                choices,
                filter,
                replacing,
                receipt_kind,
            } => {
                if let Some(kind) = receipt_kind {
                    if !replacing.is_empty() {
                        return Err(portal_chooser::Failure::refused_message(
                            "File Explorer could not prepare this selection.",
                        ));
                    }
                    portal_chooser::choose_selected(ticket, paths, choices, *filter, *kind)
                } else {
                    portal_chooser::choose(ticket, paths, choices, *filter, replacing)
                }
            }
            Self::Item { ticket, place, id } => portal_chooser::choose_item(ticket, *place, id),
            Self::Cancel { ticket } => portal_chooser::cancel(ticket),
        }
    }
}

type TerminalResult = Result<(), portal_chooser::Failure>;
#[cfg(test)]
type ManualTerminals = std::rc::Rc<
    std::cell::RefCell<Vec<(TerminalRequest, std::sync::mpsc::Sender<TerminalResult>)>>,
>;

enum TerminalExecutor {
    Threads(seeddesk_app_file_browser::owned_work::RunWorkers),
    #[cfg(test)]
    Manual(ManualTerminals),
}

enum TerminalRequest {
    Ordinary(Terminal),
    Retained(crate::file_lists::Retained<Terminal>),
}

impl TerminalRequest {
    fn new(request: Terminal, cleanup: Option<SharedContentRetirement>) -> Self {
        match cleanup {
            Some(cleanup) => Self::Retained(crate::file_lists::Retained::shared(request, cleanup)),
            None => Self::Ordinary(request),
        }
    }

    fn prepare(self) -> Self {
        match self {
            Self::Ordinary(request) => Self::Ordinary(request.prepare()),
            // The same reservation covers raw destruction during encoding,
            // then the encoded payload until its cleanup has finished.
            Self::Retained(request) => Self::Retained(request.map(Terminal::prepare)),
        }
    }

    fn get(&self) -> &Terminal {
        match self {
            Self::Ordinary(request) => request,
            Self::Retained(request) => request.get(),
        }
    }

    fn run(self) -> TerminalResult {
        self.prepare().get().run()
    }
}

impl TerminalExecutor {
    fn start(&self, request: Terminal) -> std::sync::mpsc::Receiver<TerminalResult> {
        self.start_request(TerminalRequest::Ordinary(request))
    }

    fn start_request(&self, request: TerminalRequest) -> std::sync::mpsc::Receiver<TerminalResult> {
        #[cfg(test)]
        if let Self::Manual(requests) = self {
            let (sent, received) = std::sync::mpsc::channel();
            requests.borrow_mut().push((request, sent));
            return received;
        }
        let workers = match self {
            Self::Threads(workers) => workers,
            #[cfg(test)]
            Self::Manual(_) => unreachable!(),
        };
        match workers.spawn("file-question-answer", move || request.run()) {
            Ok(received) => received,
            Err(reason) => {
                eprintln!("file-explorer: could not start the answer worker: {reason}");
                let (sent, received) = std::sync::mpsc::channel();
                let _ = sent.send(Err(portal_chooser::Failure::refused_message(
                    "File Explorer could not answer. Confirm again.",
                )));
                received
            }
        }
    }
}

/// Portal/Mutator file-question state wrapping `Chooser` and File Explorer's browser; field editing
/// and cross-app clipboard text are delegated to the shell.
pub struct Answering {
    pub chooser: Chooser,
    /// The window's logical size, which this window's chrome is laid out in.
    width: i32,
    height: i32,
    question: Question,
    strip: Strip,
    ticket: String,
    answered: bool,
    source_task: Option<(
        u64,
        seeddesk_app_file_browser::saved::OperationTask<SourceResult>,
    )>,
    source_request: u64,
    source_events: Option<calloop::channel::Sender<SourceEvent>>,
    source_listener: Option<seeddesk_app_file_browser::saved::ReadTask<()>>,
    source_hang_up: std::sync::Arc<
        std::sync::Mutex<Option<seeddesk_app_file_browser::desktop_service::HangUp>>,
    >,
    pending_source_version: Option<(usize, u64)>,
    pending_place_retry: Option<usize>,
    source_failed: bool,
    uncertain: bool,
    executor: TerminalExecutor,
    confirmation: seeddesk_app_file_browser::owned_work::OwnedWorkSlot<TerminalResult>,
    body_browser_height: i32,
}

pub(super) enum SourceEvent {
    Snapshot(Box<Question>),
    Failed(String),
    Wake,
}

enum SourceResult {
    Snapshot(Box<Question>),
    Retried(usize),
}

fn read_place_source(
    retry: Option<usize>,
    reconcile: bool,
    refresh: impl FnOnce() -> Result<Question, String>,
    retry_place: impl FnOnce(usize) -> Result<(), String>,
) -> Result<SourceResult, String> {
    if let Some(place) = retry {
        if reconcile {
            let question = refresh()?;
            if !question
                .place_sources
                .iter()
                .any(|source| source.place == place && source.retry && !source.busy)
            {
                // A lost reply does not establish that storage needs another
                // read. Recover the desktop's cached state first; its busy
                // RefreshPlaces also asks the owner to resend cached status.
                return Ok(SourceResult::Snapshot(Box::new(question)));
            }
        }
        retry_place(place)?;
        Ok(SourceResult::Retried(place))
    } else {
        refresh().map(|question| SourceResult::Snapshot(Box::new(question)))
    }
}

impl Answering {
    fn new(question: Question, ticket: String, chooser: Chooser) -> Self {
        Self {
            chooser,
            width: theme::INITIAL_WIDTH,
            height: theme::INITIAL_HEIGHT,
            strip: Strip::new(question.choices.len()),
            question,
            ticket,
            answered: false,
            source_task: None,
            source_request: 0,
            source_events: None,
            source_listener: None,
            source_hang_up: Default::default(),
            pending_source_version: None,
            pending_place_retry: None,
            source_failed: false,
            uncertain: false,
            executor: TerminalExecutor::Threads(
                seeddesk_app_file_browser::owned_work::RunWorkers::default(),
            ),
            confirmation: seeddesk_app_file_browser::owned_work::OwnedWorkSlot::default(),
            body_browser_height: 0,
        }
    }

    pub(super) fn listen_sources(&mut self, events: calloop::channel::Sender<SourceEvent>) {
        self.source_events = Some(events.clone());
        if self.question.place_sources.is_empty() || self.source_listener.is_some() || self.answered
        {
            return;
        }
        let ticket = self.ticket.clone();
        let hang_up = self.source_hang_up.clone();
        let failure = events.clone();
        let task = seeddesk_app_file_browser::saved::ReadTask::start_cancellable_named(
            "watching the file lists",
            move |cancelled| {
                let outcome: Result<(), String> = (|| {
                    let mut subscription = portal_chooser::watch_places(&ticket)?;
                    *hang_up
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) =
                        Some(subscription.hang_up_handle()?);
                    if cancelled.load(std::sync::atomic::Ordering::Relaxed) {
                        if let Some(handle) = hang_up
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .take()
                        {
                            handle.hang_up();
                        }
                        return Ok(());
                    }
                    loop {
                        let body = subscription.next_message()?;
                        let question = portal_chooser::place_notification(body)?;
                        if cancelled.load(std::sync::atomic::Ordering::Relaxed)
                            || events
                                .send(SourceEvent::Snapshot(Box::new(question)))
                                .is_err()
                        {
                            return Ok(());
                        }
                    }
                })();
                if let Err(reason) = outcome {
                    if !cancelled.load(std::sync::atomic::Ordering::Relaxed) {
                        let _ = failure.send(SourceEvent::Failed(reason));
                    }
                }
                Ok(())
            },
        );
        match task {
            Ok(task) => self.source_listener = Some(task),
            Err(reason) => {
                let _ = self
                    .source_events
                    .as_ref()
                    .unwrap()
                    .send(SourceEvent::Failed(reason));
            }
        }
    }

    pub(super) fn source_event(&mut self, event: SourceEvent) -> bool {
        if self.answered {
            return false;
        }
        match event {
            SourceEvent::Snapshot(question) => {
                self.apply_source_result(Ok(SourceResult::Snapshot(question)))
            }
            SourceEvent::Failed(reason) => {
                self.source_listener = None;
                self.apply_source_result(Err(reason))
            }
            SourceEvent::Wake => self.poll_place_sources(),
        }
    }

    fn stop_sources(&mut self) {
        if let Some(task) = self.source_listener.take() {
            task.cancel();
        }
        if let Some(handle) = self
            .source_hang_up
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            handle.hang_up();
        }
    }

    /// Computes initial window size: `INITIAL_WIDTH` wide, and tall enough for the question chrome
    /// so the embedded browser opens at File Explorer's own height.
    fn opening_size(&mut self) -> (i32, i32) {
        let width = theme::INITIAL_WIDTH;
        let trial = theme::INITIAL_HEIGHT * 2;
        self.resized(width, trial);
        let browser = self.chooser.layout().browser.height;
        (width, theme::INITIAL_HEIGHT + (trial - browser).max(0))
    }

    fn chrome(&self) -> Chrome {
        chrome_for(self)
    }

    fn scene(&self) -> Scene<'_> {
        Scene {
            chooser: &self.chooser,
            question: &self.question,
            strip: &self.strip,
            chrome: self.chrome(),
        }
    }

    pub fn lay_out(&mut self) {
        use seeddesk_app_file_browser::scroll_view::Extent;
        self.chooser.keys_elsewhere = self.strip.has_keys();
        let window = Rect::new(
            0,
            header_height(),
            self.width,
            (self.height - header_height()).max(0),
        );
        self.chooser.poll();
        let normal = chooser::layout::compute(&mut self.chooser, window);
        let minimum = chooser::layout::minimum_browser_height(&self.chooser);
        if self.question.choices.is_empty() && normal.body.height >= minimum {
            self.body_browser_height = normal.body.height;
            self.strip.view.reset();
            self.chooser
                .lay_out_scrolling_body(window, normal.body.height, 0, 0);
            return;
        }
        let gutter = seeddesk_ui::appearance::metric(12);
        let across = choices_across(normal.body.width - gutter);
        let choices_height = choice_rows_height(self.question.choices.len(), across);
        self.body_browser_height = (normal.body.height - choices_height)
            .max(chooser::layout::minimum_browser_height(&self.chooser));
        let extent = Extent::new(
            (self.body_browser_height + choices_height).max(0) as usize,
            normal.body.height.max(0) as usize,
        );
        self.strip.view.clamp(extent);
        if std::mem::take(&mut self.strip.reveal) {
            if let Some(index) = self.strip.focused {
                let start = self.body_browser_height
                    + theme::role_gap()
                    + (index / across) as i32 * choice_stride();
                self.strip.view.reveal(
                    start.max(0) as usize,
                    theme::button_height() as usize,
                    extent,
                );
            }
        }
        self.chooser.lay_out_scrolling_body(
            window,
            self.body_browser_height,
            self.strip.view.pixels(),
            gutter,
        );
    }

    pub fn resized(&mut self, width: i32, height: i32) {
        if (self.width, self.height) != (width, height) {
            self.strip.pressed = None;
            self.strip.reveal = true;
            self.strip.view.reset_wheel();
        }
        self.width = width;
        self.height = height;
        self.lay_out();
    }

    pub fn appearance_changed(&mut self) {
        let _ = self.chooser.browser.notice.refresh_language();
        self.strip.pressed = None;
        self.strip.reveal = true;
        self.strip.view.reset_wheel();
        self.lay_out();
    }

    pub fn question_stands(&self) -> bool {
        self.chooser.question_stands()
    }

    /// Whether the asking program's questions or its list of file kinds have
    /// the keys, so that no field of the browser does.
    pub fn questions_have_keys(&self) -> bool {
        !self.browser_is_modal() && (self.strip.has_keys() || self.chooser.filter_has_keys())
    }

    fn browser_is_modal(&self) -> bool {
        browser_is_modal(&self.chooser)
    }

    /// What of the strip and its scrollbar lies under the pointer, with
    /// nothing of the panel in front of it.
    fn hovered(&self, chrome: &Chrome) -> Option<Hit> {
        let (x, y) = self.chooser.pointer?;
        let (x, y) = (f64::from(x), f64::from(y));
        if self.chooser.filter_list_holds(x, y) || !choices_usable(&self.chooser) {
            return None;
        }
        self.strip
            .at(chrome, &self.question.choices, x, y)
            .or_else(|| (chrome.bar.is_shown() && chrome.bar.track.holds(x, y)).then_some(Hit::Bar))
    }

    pub fn paint(&mut self, canvas: &mut Canvas) {
        self.lay_out();
        let chrome = self.chrome();
        let enabled = choices_usable(&self.chooser);
        let hovered = self.hovered(&chrome);
        canvas.clear(theme::role_chrome());
        self.chooser.browser.text.draw_in(
            canvas,
            chrome.header.inset_xy(theme::role_padding(), 0),
            Align::Left,
            &self.question.asking_line,
            theme::small_text_size(),
            theme::role_text_muted(),
        );
        canvas.clipped(chrome.panel, |canvas| {
            chooser::paint::panel(canvas, &self.chooser);
        });
        paint_choices(
            canvas,
            &self.chooser.browser.text,
            &self.question.choices,
            &chrome,
            &self.strip,
            hovered,
            enabled,
        );
        canvas.clipped(chrome.panel, |canvas| {
            chooser::paint::in_front(canvas, &self.chooser);
        });
    }

    /// Handles a key press or repeat not consumed by a text field; returns `(needs_redraw,
    /// clipboard_request)`.
    pub fn key(
        &mut self,
        desk: &mut Desk<Explorer>,
        window: WindowId,
        pressed: Key,
        modifiers: TextFieldModifiers,
        typed: Option<&str>,
    ) -> (bool, Option<WindowClipboard>) {
        // Sidebar divider takes F8 and its movement keys (including Tab) before the strip, stealing
        // keyboard focus from the strip while active.
        if !self.question_stands()
            && self.chooser.showing_place().is_none()
            && self.chooser.browser.divider_key(pressed, modifiers.control)
        {
            if self.chooser.browser.sidebar_split.has_keys() {
                self.strip.focused = None;
                self.strip.close();
            }
            return (true, None);
        }
        if !self.question_stands() && !self.browser_is_modal() {
            let mut chrome = self.chrome();
            if pressed == Key::Tab
                && !modifiers.control
                && !modifiers.alt
                && !self.question.choices.is_empty()
            {
                self.walk_by_tab(modifiers.shift);
                return (true, None);
            }
            if self
                .strip
                .focused
                .is_some_and(|index| !chrome.shows_whole(index))
            {
                self.strip.reveal = true;
                self.lay_out();
                chrome = self.chrome();
            }
            if self
                .strip
                .key(&mut self.question.choices, &chrome, pressed, typed)
            {
                return (true, None);
            }
        }
        let asked = asked(&self.chooser);
        let (outcome, clipboard) = self.chooser.window_key(pressed, modifiers, typed);
        if self.chooser.browser.focus == seeddesk_app_file_browser::app::Focus::Filter {
            self.strip.focused = None;
            self.strip.close();
        }
        self.settle(desk, window, asked, outcome);
        (true, clipboard)
    }

    pub fn pointer(
        &mut self,
        desk: &mut Desk<Explorer>,
        window: WindowId,
        event: &PointerEvent,
    ) -> bool {
        let (x, y) = event.position;
        match &event.kind {
            // [`Self::hover`] answers for these.
            PointerEventKind::Enter { .. }
            | PointerEventKind::Motion { .. }
            | PointerEventKind::Leave { .. } => false,
            PointerEventKind::Press { button, .. } if *button == BTN_LEFT => {
                self.moved(x, y);
                // When an in-panel prompt or modal is active, bypass the strip and fields so only
                // the panel's prompt buttons can receive the press.
                if !self.question_stands()
                    && !self.browser_is_modal()
                    && !self.chooser.filter_list_open()
                {
                    // When the strip or the list of file kinds held keyboard focus, the shell
                    // skipped `desk.fields()` for this press; if the strip did not claim it,
                    // retroactively offer it to the fields now.
                    let fields_passed_over = self.questions_have_keys();
                    let chrome = self.chrome();
                    if self.strip.press(&chrome, &self.question.choices, x, y) {
                        self.chooser.give_up_keys();
                        return true;
                    }
                    if self.strip.view.press(chrome.bar, x, y, chrome.extent) {
                        self.strip.close();
                        self.lay_out();
                        return true;
                    }
                    let shift = desk.modifiers().shift;
                    if fields_passed_over && desk.fields().press(&mut self.chooser, x, y, shift) {
                        return true;
                    }
                }
                // Only the words of a dialog are left for selecting them.
                self.chooser.press_with_modifiers(desk.modifiers()) || !self.browser_is_modal()
            }
            PointerEventKind::Press { button, .. } if *button == BTN_RIGHT => {
                self.moved(x, y);
                self.chooser.secondary_press()
            }
            PointerEventKind::Press { button, .. } if *button == BTN_MIDDLE => {
                self.moved(x, y);
                self.chooser.middle_press()
            }
            PointerEventKind::Press { button, .. } if matches!(*button, BTN_SIDE | BTN_EXTRA) => {
                self.moved(x, y);
                self.strip.close();
                self.chooser.step_history(*button == BTN_EXTRA)
            }
            PointerEventKind::Release { button, time, .. } if *button == BTN_LEFT => {
                self.moved(x, y);
                let chrome = self.chrome();
                if self.strip.view.release() {
                    return true;
                }
                if self
                    .strip
                    .release(&chrome, &mut self.question.choices, x, y)
                {
                    return true;
                }
                let asked = asked(&self.chooser);
                let outcome = self.chooser.release(*time);
                self.settle(desk, window, asked, outcome);
                true
            }
            PointerEventKind::Axis { .. } if self.chooser.browser.sidebar_split.is_held() => false,
            PointerEventKind::Axis { vertical, .. } => {
                let wheel = seeddesk_app_file_browser::scroll_view::Wheel::of(vertical);
                let chrome = self.chrome();
                if self.chooser.pointer.is_some_and(|(x, y)| {
                    self.chooser.filter_list_holds(f64::from(x), f64::from(y))
                }) {
                    self.strip.view.reset_wheel();
                    return self.chooser.wheel(wheel);
                }
                if !self.question_stands()
                    && !self.browser_is_modal()
                    && self.strip.wheel(
                        &chrome,
                        &self.question.choices,
                        self.chooser.pointer,
                        wheel,
                    )
                {
                    self.strip.view.reset_wheel();
                    self.chooser.reset_wheel();
                    return true;
                }
                if !self.browser_is_modal()
                    && !self.question_stands()
                    && chrome.bar.is_shown()
                    && self.chooser.pointer.is_some_and(|(x, y)| {
                        let questions_y =
                            chrome.body.y + self.body_browser_height + theme::role_gap()
                                - self.strip.view.pixels();
                        (chrome.body.holds(f64::from(x), f64::from(y)) && y >= questions_y)
                            || chrome.bar.track.holds(f64::from(x), f64::from(y))
                    })
                {
                    self.strip.close();
                    self.strip.pressed = None;
                    self.strip
                        .view
                        .wheel(wheel, choice_stride() as usize, 1.0, chrome.extent);
                    self.chooser.reset_wheel();
                    self.lay_out();
                    return true;
                }
                self.strip.view.reset_wheel();
                self.chooser.wheel(wheel)
            }
            PointerEventKind::Press { .. } | PointerEventKind::Release { .. } => false,
        }
    }

    /// Tab and Shift+Tab go round the whole window: the panel's own places,
    /// then the asking program's questions, and the panel again.
    fn walk_by_tab(&mut self, backwards: bool) {
        if self.strip.focused.is_some() {
            if !self.strip.step_by_tab(backwards) {
                self.chooser.enter_by_tab(backwards);
                self.reveal_browser();
                return;
            }
        } else if self.chooser.step_by_tab(backwards) {
            self.strip.close();
            return;
        } else {
            self.strip.close();
            self.chooser.give_up_keys();
            self.strip.enter_by_tab(backwards);
        }
        self.strip.reveal = true;
        self.lay_out();
    }

    fn reveal_browser(&mut self) {
        self.strip.view.reset();
        self.lay_out();
    }

    /// The pointer moved over the window or left it, and what of the window
    /// looks different for it.
    pub fn hover(&mut self, event: &PointerEvent) -> Damage {
        if !matches!(event.kind, PointerEventKind::Leave { .. }) {
            return self.moved(event.position.0, event.position.1);
        }
        let chrome = self.chrome();
        let lit = self.hovered(&chrome).is_some() || self.strip.pressed.is_some();
        self.strip.pressed = None;
        let held = self.strip.view.release();
        self.strip.view.reset_wheel();
        let left = self.chooser.leave_pointer();
        if lit || held {
            Damage::Everything
        } else {
            left
        }
    }

    fn moved(&mut self, x: f64, y: f64) -> Damage {
        let at = (
            i32::try_from(x as i64).unwrap_or(i32::MAX),
            i32::try_from(y as i64).unwrap_or(i32::MAX),
        );
        let chrome = self.chrome();
        if self.strip.view.held() {
            let moved = self.strip.view.drag(chrome.bar, x, y, chrome.extent);
            if moved {
                self.lay_out();
                return Damage::Everything;
            }
            return Damage::Nothing;
        }
        let in_body = |at: Option<(i32, i32)>| {
            at.is_some_and(|(x, y)| {
                chrome.body.holds(f64::from(x), f64::from(y))
                    || chrome.bar.track.holds(f64::from(x), f64::from(y))
            })
        };
        if in_body(self.chooser.pointer) != in_body(Some(at)) {
            self.strip.view.reset_wheel();
        }
        let before = self.hovered(&chrome);
        let changed = self.chooser.move_pointer(Some(at));
        let highlighted = self.strip.pointed(&chrome, &self.question.choices, x, y);
        if highlighted || before != self.hovered(&chrome) {
            Damage::Everything
        } else {
            changed
        }
    }

    fn hovered_button_state(&self) -> Option<ButtonState> {
        let chrome = self.chrome();
        let over_strip = self
            .hovered(&chrome)
            .is_some_and(|hit| !matches!(hit, Hit::List | Hit::Bar));
        if over_strip && !self.question_stands() && !self.browser_is_modal() {
            return Some(ButtonState::Hovered);
        }
        self.chooser.hovered_button_state()
    }

    pub fn cursor(&self) -> CursorShape {
        if self.chooser.browser.divider_cursor().is_some()
            || (!self.question_stands() && self.chooser.hovered() == Some(Target::Browser))
        {
            return self.chooser.browser.cursor();
        }
        CursorShape::for_button(self.hovered_button_state())
    }

    pub fn poll(&mut self, desk: &mut Desk<Explorer>, window: WindowId) -> bool {
        let asked = asked(&self.chooser);
        let mut changed = self.chooser.poll() | self.poll_place_sources();
        changed |= self.finish_confirmation(desk, window);
        if let Some(outcome) = self.chooser.take_outcome() {
            self.settle(desk, window, asked, outcome);
            changed = true;
        }
        // Async worker completion in `poll` can raise a modal prompt without new input; close any
        // open strip list and clear `pressed` so nothing stays stuck behind it.
        if self.question_stands() || self.browser_is_modal() {
            changed |= self.strip.close();
            self.strip.pressed = None;
        }
        changed
    }

    pub fn place_source_wait(&self, now: std::time::Instant) -> Option<std::time::Duration> {
        // Deliveries wake the loop through its channel. Only the exceptional
        // moved-control guard needs a deadline; no RPC polling is installed.
        self.chooser.place_wait(now)
    }

    fn poll_place_sources(&mut self) -> bool {
        if self.answered {
            return false;
        }
        let mut changed = false;
        if let Some(label) = self.chooser.take_place_retry() {
            if let Some(source) = self.question.place_sources.iter().find(|source| {
                self.question
                    .places
                    .get(source.place)
                    .is_some_and(|place| place.label == label)
            }) {
                self.source_request = self
                    .source_request
                    .checked_add(1)
                    .expect("place request identity exhausted");
                self.pending_source_version = Some((source.place, source.revision));
                self.chooser.set_place_busy(&label, true);
                self.pending_place_retry = Some(source.place);
                changed = true;
            }
        }
        if let Some((serial, result)) = self
            .source_task
            .as_ref()
            .and_then(|(serial, task)| task.poll().map(|result| (*serial, result)))
        {
            self.source_task = None;
            if serial == self.source_request {
                changed |= self.apply_source_result(result);
            }
        }
        if self.source_task.is_none() {
            let retry = self.pending_place_retry.take();
            let should_read = retry.is_some();
            if should_read {
                let ticket = self.ticket.clone();
                let reconcile = self.source_failed;
                if self.source_listener.is_none() {
                    if let Some(events) = self.source_events.clone() {
                        self.listen_sources(events);
                    }
                }
                let wake = self.source_events.clone();
                let task = seeddesk_app_file_browser::saved::OperationTask::start(
                    move || {
                        read_place_source(
                            retry,
                            reconcile,
                            || portal_chooser::reconcile_places(&ticket),
                            |place| portal_chooser::retry_place(&ticket, place),
                        )
                    },
                    move || {
                        if let Some(events) = wake {
                            let _ = events.send(SourceEvent::Wake);
                        }
                    },
                );
                self.source_task = Some((
                    self.source_request,
                    task.unwrap_or_else(|reason| {
                        if let Some(events) = &self.source_events {
                            let _ = events.send(SourceEvent::Wake);
                        }
                        seeddesk_app_file_browser::saved::OperationTask::ready(Err(reason))
                    }),
                ));
            }
        }
        changed
    }

    fn apply_source_result(&mut self, result: Result<SourceResult, String>) -> bool {
        match result {
            Ok(SourceResult::Snapshot(question)) => {
                for source in &question.place_sources {
                    if self.pending_source_version.is_some_and(|(place, version)| {
                        place == source.place && source.revision <= version && !source.busy
                    }) {
                        continue;
                    }
                    if self.pending_source_version.is_some_and(|(place, version)| {
                        place == source.place && source.revision > version
                    }) {
                        self.pending_source_version = None;
                    }
                    let Some(place) = question.places.get(source.place) else {
                        continue;
                    };
                    let current = self
                        .question
                        .place_sources
                        .iter()
                        .find(|current| current.place == source.place);
                    if current.is_some_and(|current| source.revision < current.revision) {
                        continue;
                    }
                    self.chooser.update_place(
                        source.place,
                        chooser::Place {
                            label: place.label.clone(),
                            when_empty: place.when_empty.clone(),
                            items: place
                                .items
                                .iter()
                                .map(|item| chooser::Item {
                                    id: item.id.clone(),
                                    label: item.label.clone(),
                                    detail: item.detail.clone(),
                                })
                                .collect(),
                        },
                    );
                    self.chooser.set_place_status(
                        &place.label,
                        source.status.clone(),
                        source.retry,
                    );
                    self.chooser.set_place_busy(&place.label, source.busy);
                    if let Some(current) = self
                        .question
                        .place_sources
                        .iter_mut()
                        .find(|current| current.place == source.place)
                    {
                        *current = source.clone();
                    }
                    if let Some(current) = self.question.places.get_mut(source.place) {
                        *current = place.clone();
                    }
                }
                self.source_failed = false;
            }
            Ok(SourceResult::Retried(place)) => {
                self.source_failed = false;
                let _ = place;
            }
            Err(reason) => {
                self.source_failed = true;
                self.pending_source_version = None;
                for source in &self.question.place_sources {
                    if let Some(place) = self.question.places.get(source.place) {
                        self.chooser.set_place_busy(&place.label, false);
                        self.chooser.set_place_status(
                            &place.label,
                            Some(crate::chooser_locale::detail(
                                "The list could not be updated.",
                                &format!("{}\n{reason}", place.label),
                            )),
                            true,
                        );
                    }
                }
            }
        }
        true
    }

    pub fn dismiss(&mut self, desk: &mut Desk<Explorer>, window: WindowId) {
        if self.chooser.request_close() != Outcome::Cancelled {
            return;
        }
        self.answer(desk, window, None, Vec::new());
    }

    pub fn closing(&mut self) {
        self.cancel_now();
    }

    fn cancel_now(&mut self) {
        self.stop_sources();
        if !self.answered {
            self.answered = true;
            let _ = self.executor.start(Terminal::Cancel {
                ticket: self.ticket.clone(),
            });
        }
    }

    fn start_confirmation(&mut self, request: Terminal) {
        self.start_retained_confirmation(request, None);
    }

    fn start_retained_confirmation(
        &mut self,
        request: Terminal,
        cleanup: Option<SharedContentRetirement>,
    ) {
        let request = TerminalRequest::new(request, cleanup);
        if self.answered || self.uncertain || self.confirmation.is_busy() {
            return;
        }
        let executor = &self.executor;
        if self
            .confirmation
            .start_foreground(|| executor.start_request(request))
            .is_ok()
        {
            self.chooser.set_confirm_busy(true);
        }
    }

    fn finish_confirmation(&mut self, desk: &mut Desk<Explorer>, window: WindowId) -> bool {
        use seeddesk_app_file_browser::owned_work::{Completion, WorkerReply};
        let Some(received) = self.confirmation.try_receive() else {
            return false;
        };
        let result = match received.reply {
            WorkerReply::Answer(result) => result,
            WorkerReply::Disconnected => Err(portal_chooser::Failure::uncertain_message(
                "File Explorer could not confirm whether its answer reached the program.",
            )),
        };
        self.chooser.set_confirm_busy(false);
        let completion = if result.is_ok() {
            Completion::Succeeded
        } else {
            Completion::Failed
        };
        self.confirmation
            .accept(&received.token, completion)
            .expect("the delivered answer belongs to this question");
        if self.answered {
            return true;
        }
        match result {
            Ok(()) => {
                self.answered = true;
                desk.close(window);
            }
            Err(reason) => {
                self.uncertain = reason.uncertain();
                self.chooser.set_confirm_blocked(self.uncertain);
                if let Some(message) = reason.owned_message() {
                    let _ = self.chooser.browser.notice.say_owned(
                        message.clone(),
                        seeddesk_app_file_browser::status_line::Tone::Trouble,
                    );
                } else {
                    self.chooser.browser.notice.say(
                        seeddesk_app_file_browser::status_line::Words::trouble(
                            reason.reason().into_owned(),
                        ),
                    );
                }
            }
        }
        true
    }

    /// Appends the chooser's commands to the window table for the palette and shortcut sheet;
    /// disables all other commands while an in-panel prompt stands.
    pub fn add_commands(&self, table: &mut Table<u32>) {
        if self.question_stands() {
            for command in &mut table.commands {
                command.enabled = false;
            }
        }
        // Nothing the question offers lacks a number; one that did would be
        // left out rather than run as something else.
        let mut question = self
            .chooser
            .commands()
            .map(|target| command_number(target).unwrap_or(0));
        question.commands.retain(|command| command.action != 0);
        table.commands.extend(question.commands);
    }

    pub fn command(
        &mut self,
        desk: &mut Desk<Explorer>,
        window: WindowId,
        number: u32,
    ) -> Option<bool> {
        if let Some(target) = command_target(number) {
            let asked = asked(&self.chooser);
            let outcome = self.chooser.command(target);
            self.settle(desk, window, asked, outcome);
            return Some(true);
        }
        // Behind an in-panel question, nothing of the browser's can be
        // reached.
        self.question_stands().then_some(false)
    }

    pub fn inspect(&self, x: f64, y: f64) -> Option<WidgetInspectionPayload> {
        payload(&self.scene(), x, y)
    }

    pub fn inventory(&self, max_nodes: u32) -> seeddesk_app_ui::inventory::Inventory {
        inventory(&self.scene(), max_nodes)
    }

    /// Handles a panel `Outcome`; `asked` is the pending overwrite snapshot captured right before
    /// the input.
    fn settle(
        &mut self,
        desk: &mut Desk<Explorer>,
        window: WindowId,
        asked: Option<(PathBuf, Vec<PathBuf>)>,
        outcome: Outcome,
    ) {
        match outcome {
            Outcome::Nothing => {}
            // Field editing keys go to the shared text input first; this handles only
            // panel-initiated clipboard actions via the same desktop clipboard.
            Outcome::Clipboard(Clipboard::Offer(text) | Clipboard::Took(text)) => {
                if !text.is_empty() {
                    desk.clipboard().copy(text);
                }
            }
            Outcome::Clipboard(Clipboard::Wanted) => {
                use seeddesk_app_file_browser::field_input::Host as _;
                if let Some(view) = self.chooser.text_field() {
                    let token = view.field.token();
                    desk.clipboard().paste(token);
                }
            }
            Outcome::Cancelled => {
                self.dismiss(desk, window);
            }
            Outcome::Chose(Chosen::Path(path)) => {
                let replacing = asked
                    .filter(|(answer, _)| *answer == path)
                    .map(|(_, existing)| existing)
                    .unwrap_or_default();
                let (raw_paths, cleanup) = match self.chooser.take_retained_answer_paths() {
                    Some((paths, cleanup)) => (paths, Some(cleanup)),
                    None => (self.chooser.take_answer_paths(), None),
                };
                let choices = self
                    .question
                    .choices
                    .iter()
                    .map(|choice| (choice.id.clone(), choice.selected.clone()))
                    .collect();
                self.start_retained_confirmation(
                    Terminal::ChoosePaths {
                        ticket: self.ticket.clone(),
                        paths: raw_paths,
                        fallback: path,
                        choices,
                        filter: self.chooser.active_filter(),
                        replacing,
                        receipt_kind: self.question.selection_receipts.then_some(
                            if self.question.asking == Asking::OpenFolder {
                                seeddesk_app_file_browser::file_question::SelectionKind::Directory
                            } else {
                                seeddesk_app_file_browser::file_question::SelectionKind::File
                            },
                        ),
                    },
                    cleanup,
                );
            }
            Outcome::Chose(Chosen::Item { place, id }) => {
                self.start_confirmation(Terminal::Item {
                    ticket: self.ticket.clone(),
                    place,
                    id,
                });
            }
        }
    }

    fn answer(
        &mut self,
        desk: &mut Desk<Explorer>,
        window: WindowId,
        paths: Option<Vec<Vec<u8>>>,
        replacing: Vec<Vec<u8>>,
    ) {
        if self.answered {
            return;
        }
        if let Some(paths) = paths {
            let choices = self
                .question
                .choices
                .iter()
                .map(|choice| (choice.id.clone(), choice.selected.clone()))
                .collect();
            self.start_retained_confirmation(
                Terminal::Choose {
                    ticket: self.ticket.clone(),
                    paths,
                    choices,
                    filter: self.chooser.active_filter(),
                    replacing,
                    receipt_kind: self.question.selection_receipts.then_some(
                        if self.question.asking == Asking::OpenFolder {
                            seeddesk_app_file_browser::file_question::SelectionKind::Directory
                        } else {
                            seeddesk_app_file_browser::file_question::SelectionKind::File
                        },
                    ),
                },
                None,
            );
        } else {
            self.cancel_now();
            desk.close(window);
        }
    }
}

fn path_bytes(path: &Path) -> Option<Vec<u8>> {
    use std::os::unix::ffi::OsStrExt;
    let bytes = path.as_os_str().as_bytes();
    (!bytes.is_empty() && !bytes.contains(&0)).then(|| bytes.to_vec())
}

fn browser_is_modal(chooser: &Chooser) -> bool {
    chooser.browser.network.panel_open()
        || chooser.browser.dialog.is_some()
        || chooser.browser.context_menu.is_some()
}

/// Whether the asking program's own questions can be answered just now, which
/// is what they are drawn, inspected and reported as.
fn choices_usable(chooser: &Chooser) -> bool {
    !chooser.question_stands() && (!browser_is_modal(chooser) || chooser.browser.renaming())
}

/// Everything a **Point at...** answer about this window reads: the same
/// panel, questions and chrome the frame was painted from.
struct Scene<'a> {
    chooser: &'a Chooser,
    question: &'a Question,
    strip: &'a Strip,
    chrome: Chrome,
}

fn payload(scene: &Scene<'_>, x: f64, y: f64) -> Option<WidgetInspectionPayload> {
    let browser = seeddesk_app_file_browser::layout::compute(&scene.chooser.browser);
    payload_in(scene, &browser, x, y)
}

/// Inspection hit-test using a precomputed browser `Layout` so whole-window inventory queries do
/// not recompute layout per point.
fn payload_in(
    scene: &Scene<'_>,
    browser: &seeddesk_app_file_browser::layout::Layout,
    x: f64,
    y: f64,
) -> Option<WidgetInspectionPayload> {
    let chrome = &scene.chrome;
    let choices = &scene.question.choices;
    if !x.is_finite() || !y.is_finite() || !chrome.window.holds(x, y) {
        return None;
    }
    let mut hierarchy = Hierarchy::new();
    hierarchy.push_rect(
        &scene.question.title,
        "window",
        false,
        chrome.window,
        &[HEADER_DEFINITION, CHROME_DRAW],
    );
    if chrome.header.holds(x, y) {
        hierarchy.push_rect(
            scene.question.asking_line.clone(),
            "status",
            false,
            chrome.header,
            &[HEADER_DEFINITION, CHROME_DRAW],
        );
        return hierarchy.finish(x, y);
    }
    // The panel's open list of file kinds stands over the questions too.
    if scene.chooser.filter_list_holds(x, y) {
        chooser::inspect::nodes_in(scene.chooser, browser, &mut hierarchy, x, y);
        return hierarchy.finish(x, y);
    }
    let usable = choices_usable(scene.chooser);
    // An open list stands over everything else, the panel included.
    if let Some((index, list)) = scene.strip.open_list(chrome, choices).filter(|_| usable) {
        if list.frame.holds(x, y) {
            let choice = &choices[index];
            hierarchy.push_rect(
                choice.label.clone(),
                "menu",
                false,
                Rect::from(list.frame),
                &[CHOICES_DEFINITION, combobox::LIST_DRAW],
            );
            if let Some(option) = list.option_at(x, y) {
                if let Some(row) = combobox::option(&list, option) {
                    hierarchy.push_rect(
                        choice
                            .options
                            .get(option)
                            .map_or_else(String::new, |(_, label)| label.clone()),
                        "menu-item",
                        true,
                        row,
                        &[CHOICES_DEFINITION, combobox::LIST_DRAW, CHOICE_ACTION],
                    );
                }
            }
            return hierarchy.finish(x, y);
        }
    }
    if chrome.bar.is_shown() && chrome.bar.track.holds(x, y) {
        hierarchy.push_rect(
            crate::chooser_locale::text("Scroll the file list and questions"),
            "scrollbar",
            usable,
            chrome.bar.track,
            &[
                CHOICES_DEFINITION,
                seeddesk_app_file_browser::scrollbar::DRAW,
                CHOICE_ACTION,
            ],
        );
        return hierarchy.finish(x, y);
    }
    for (choice, area) in choices.iter().zip(&chrome.choices) {
        let (label, control) = (chrome.shown(area.label), chrome.shown(area.control));
        if label.holds(x, y) {
            hierarchy.push_rect(
                choice.label.clone(),
                "text",
                false,
                label,
                &[CHOICES_DEFINITION, CHROME_DRAW],
            );
            return hierarchy.finish(x, y);
        }
        if !control.holds(x, y) {
            continue;
        }
        if choice.is_yes_or_no() {
            hierarchy.push_rect(
                choice.label.clone(),
                "checkbox",
                usable,
                control,
                &[CHOICES_DEFINITION, CHROME_DRAW, CHOICE_ACTION],
            );
        } else {
            hierarchy.push_rect(
                choice_label(choice),
                "combobox",
                usable,
                control,
                &[CHOICES_DEFINITION, combobox::FIELD_DRAW, CHOICE_ACTION],
            );
        }
        return hierarchy.finish(x, y);
    }

    chooser::inspect::nodes_in(scene.chooser, browser, &mut hierarchy, x, y);
    hierarchy.finish(x, y)
}

fn inventory(scene: &Scene<'_>, max_nodes: u32) -> seeddesk_app_ui::inventory::Inventory {
    use seeddesk_app_ui::inventory_is_rect as is_rect;
    use seeddesk_app_ui::inventory_probe as probe;
    let chrome = &scene.chrome;
    let choices = &scene.question.choices;
    let window = chrome.window;
    let usable = choices_usable(scene.chooser);
    let list = scene.strip.open_list(chrome, choices).filter(|_| usable);
    let mut points = Vec::new();
    probe!(&mut points, window, window, chrome.header);
    if chrome.bar.is_shown() {
        probe!(&mut points, window, chrome.bar.track);
    }
    for area in &chrome.choices {
        probe!(
            &mut points,
            window,
            chrome.shown(area.label),
            chrome.shown(area.control)
        );
    }
    if let Some((_, list)) = list {
        probe!(&mut points, window, Rect::from(list.frame));
        for (_, row) in list.shown() {
            probe!(&mut points, window, Rect::from(row));
        }
    }
    let browser = seeddesk_app_file_browser::layout::compute(&scene.chooser.browser);
    points.extend(chooser::inspect::inventory_points_in(
        scene.chooser,
        &browser,
    ));
    let mut answer = seeddesk_app_ui::inventory::collect(
        build_id(),
        max_nodes,
        points,
        |x, y| payload_in(scene, &browser, x, y),
        seeddesk_app_file_browser::inspect::leaf_roles(&browser),
        |node| {
            let mut interaction =
                chooser::inspect::inventory_interaction_in(scene.chooser, &browser, node);
            for (index, (choice, area)) in choices.iter().zip(&chrome.choices).enumerate() {
                if !is_rect!(node, chrome.shown(area.control)) || !interaction.interactive {
                    continue;
                }
                interaction.enabled(usable);
                interaction.focused = Some(usable && scene.strip.focused == Some(index));
                if choice.is_yes_or_no() {
                    interaction.checked = Some(choice.is_yes());
                } else {
                    interaction.expanded = Some(list.is_some_and(|(open, _)| open == index));
                }
            }
            if let Some((index, list)) = list {
                for (option, row) in list.shown() {
                    if is_rect!(node, Rect::from(row)) && node.role == "menu-item" {
                        interaction.selected = Some(choices[index].selected_index() == option);
                    }
                }
            }
            interaction
        },
    );
    // A list of options reports the answer it shows as its value, as a text
    // field does.
    for (choice, area) in choices.iter().zip(&chrome.choices) {
        if choice.is_yes_or_no() {
            continue;
        }
        for node in &mut answer.nodes {
            if node.role == "combobox" && is_rect!(node, chrome.shown(area.control)) {
                node.value = Some(seeddesk_app_ui::inventory::Value::text(
                    choice.selected_label(),
                    None,
                ));
            }
        }
    }
    chooser::inspect::attach_inventory_in(scene.chooser, &browser, &mut answer);
    answer.bound();
    answer
}

impl Drop for Answering {
    fn drop(&mut self) {
        self.stop_sources();
    }
}

/// A question asking for several files, standing in `folder`.
#[cfg(test)]
pub(crate) fn answering_for_test(folder: &Path) -> Answering {
    tests::answering(folder)
}

#[cfg(test)]
pub(crate) fn panel_for_test(folder: &Path, kept: &crate::Kept) -> Chooser {
    let mut question = tests::question(Asking::OpenFile);
    question.folder = folder.as_os_str().as_encoded_bytes().to_vec();
    panel_for(&question, Text::new().unwrap(), None, kept)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::portal_chooser::{Choice, Filter};
    use seeddesk_app_file_browser::test_support::Directory;
    use std::os::unix::ffi::OsStrExt;

    /// The window the strip's arithmetic is checked in: wide enough for
    /// three questions across, and tall enough for the panel and two rows.
    const WINDOW_WIDTH: i32 = 1050;
    const WINDOW_HEIGHT: i32 = 752;

    fn fixture_panel_for(
        question: &Question,
        text: Text,
        start: Option<&Path>,
        sidebar: Option<&split_pane::Memory>,
    ) -> Chooser {
        let kept = crate::Kept {
            sidebar: sidebar.cloned(),
            ..crate::Kept::default()
        };
        let mut chooser = super::panel_for(question, text, start, &kept);
        crate::finish_fixture_listing(&mut chooser.browser);
        chooser
    }

    pub(super) fn question(asking: Asking) -> Question {
        Question {
            title: "Open a file".to_owned(),
            accept: "Open".to_owned(),
            asking_line: "Asked for by firefox (process 42).".to_owned(),
            asking,
            multiple: false,
            selection_receipts: false,
            confirm_broad_folder: false,
            seeddesk_places: Vec::new(),
            kept_places: Vec::new(),
            save_files: Vec::new(),
            folder: b"/tmp".to_vec(),
            name: String::new(),
            filters: Vec::new(),
            active_filter: 0,
            choices: Vec::new(),
            places: Vec::new(),
            place_sources: Vec::new(),
        }
    }

    pub(super) fn answering(folder: &Path) -> Answering {
        let mut asked = question(Asking::OpenFile);
        asked.folder = folder.as_os_str().as_bytes().to_vec();
        asked.multiple = true;
        let chooser = fixture_panel_for(&asked, Text::new().unwrap(), None, None);
        Answering::new(asked, "file-chooser:abcd".into(), chooser)
    }

    #[test]
    fn retry_after_a_lost_place_reply_reconciles_before_requesting_more_storage_work() {
        for (busy, retry) in [(true, false), (false, false), (false, true)] {
            let mut snapshot = question(Asking::OpenFile);
            snapshot.place_sources.push(portal_chooser::PlaceSource {
                place: 0,
                status: Some("Drive is offline".into()),
                retry,
                busy,
                revision: 2,
            });
            let expected = snapshot.clone();
            let refreshed = std::cell::Cell::new(false);
            let retried = std::cell::Cell::new(None);
            let result = read_place_source(
                Some(0),
                true,
                || {
                    refreshed.set(true);
                    Ok(snapshot)
                },
                |place| {
                    assert!(refreshed.get(), "first determine what the lost reply meant");
                    retried.set(Some(place));
                    Ok(())
                },
            )
            .unwrap();
            assert!(refreshed.get());
            if retry && !busy {
                assert!(matches!(result, SourceResult::Retried(0)));
                assert_eq!(retried.get(), Some(0));
            } else {
                let SourceResult::Snapshot(snapshot) = result else {
                    panic!("cached state must be returned");
                };
                assert_eq!(*snapshot, expected);
                assert_eq!(
                    retried.get(),
                    None,
                    "a lost reply creates no extra filesystem read"
                );
            }
        }
    }

    #[test]
    fn place_source_reader_coalesces_retry_and_rejects_old_and_closed_snapshots() {
        use seeddesk_app_file_browser::saved::OperationTask;
        let mut asked = question(Asking::OpenFile);
        asked.places.push(portal_chooser::Place {
            label: "Recent files".into(),
            when_empty: "No recent files".into(),
            items: vec![portal_chooser::Item {
                id: "kept".into(),
                label: "Kept".into(),
                detail: "offline".into(),
            }],
        });
        asked.place_sources.push(portal_chooser::PlaceSource {
            place: 0,
            status: Some("1 unreadable: drive offline".into()),
            retry: true,
            busy: false,
            revision: 5,
        });
        let chooser = panel_for(&asked, Text::new().unwrap(), None, &crate::Kept::default());
        let mut answering = Answering::new(asked.clone(), "fixture-ticket".into(), chooser);
        let (send, receive) = std::sync::mpsc::channel();
        answering.source_task = Some((0, OperationTask::from_receiver(receive)));
        for serial in 1..=100 {
            answering.source_request = serial;
            answering.pending_place_retry = Some(0);
            assert!(!answering.poll_place_sources());
            assert_eq!(answering.source_task.as_ref().unwrap().0, 0);
        }
        assert_eq!(answering.pending_place_retry, Some(0));
        // Retiring the explicitly queued retry lets this fixture inspect the
        // held reply without starting a real desktop service call.
        answering.pending_place_retry = None;
        send.send(Ok(SourceResult::Snapshot(Box::new(asked.clone()))))
            .unwrap();
        answering.poll_place_sources();
        assert_eq!(
            answering.question, asked,
            "the stale owner cannot install its reply"
        );
        assert!(answering.source_task.is_none());

        let mut old = asked.clone();
        old.place_sources[0].revision = 4;
        old.places[0].items.clear();
        answering.source_task = Some((
            100,
            OperationTask::ready(Ok(SourceResult::Snapshot(Box::new(old)))),
        ));
        answering.poll_place_sources();
        assert_eq!(
            answering.question, asked,
            "an older per-place revision cannot erase the cached rows"
        );
        assert_eq!(answering.chooser.places()[0].items[0].id, "kept");

        answering.question.place_sources[0].busy = true;
        assert_eq!(answering.place_source_wait(std::time::Instant::now()), None);
        assert!(!answering.poll_place_sources());
        assert!(
            answering.source_task.is_none(),
            "checking waits only for deliveries"
        );
        let mut fresh = asked;
        fresh.place_sources[0].revision = 6;
        fresh.place_sources[0].status = None;
        fresh.place_sources[0].retry = false;
        fresh.places[0].items[0].label = "Fresh".into();
        assert!(answering.source_event(SourceEvent::Snapshot(Box::new(fresh.clone()))));
        assert_eq!(answering.question, fresh);
        assert_eq!(answering.chooser.places()[0].items[0].label, "Fresh");
        answering.answered = true;
        let before = answering.question.clone();
        fresh.place_sources[0].revision = 7;
        fresh.places[0].items.clear();
        answering.source_task = Some((
            100,
            OperationTask::ready(Ok(SourceResult::Snapshot(Box::new(fresh)))),
        ));
        assert!(!answering.poll_place_sources());
        assert_eq!(
            answering.question, before,
            "a retired question cannot install a late answer"
        );
    }

    fn encoding() -> Choice {
        Choice {
            id: "encoding".to_owned(),
            label: "Encoding".to_owned(),
            options: vec![
                ("utf8".to_owned(), "Unicode".to_owned()),
                ("latin1".to_owned(), "Latin-1".to_owned()),
                ("sjis".to_owned(), "Shift JIS".to_owned()),
            ],
            selected: "utf8".to_owned(),
        }
    }

    fn read_only() -> Choice {
        Choice {
            id: "readonly".to_owned(),
            label: "Read only".to_owned(),
            options: Vec::new(),
            selected: "false".to_owned(),
        }
    }

    fn questions(count: usize) -> Vec<Choice> {
        (0..count)
            .map(|index| {
                if index % 2 == 0 {
                    encoding()
                } else {
                    read_only()
                }
            })
            .collect()
    }

    fn middle(area: Rect) -> (f64, f64) {
        (f64::from(area.centre_x()), f64::from(area.centre_y()))
    }

    fn painted(
        choices: &[Choice],
        chrome: &Chrome,
        strip: &Strip,
        enabled: bool,
    ) -> impl Fn(i32, i32) -> u32 {
        let text = Text::new().expect("the font");
        let (width, height) = (chrome.window.width, chrome.window.height);
        let mut bytes = vec![0_u8; usize::try_from(width * height * 4).expect("a frame")];
        let mut canvas = Canvas::new(&mut bytes, width, height, 1);
        canvas.clear(theme::role_dialog());
        paint_choices(&mut canvas, &text, choices, chrome, strip, None, enabled);
        let pixels = (0..height)
            .flat_map(|y| (0..width).map(move |x| (x, y)))
            .map(|(x, y)| canvas.pixel(x, y))
            .collect::<Vec<_>>();
        seeddesk_app_file_browser::frame_png::keep(&bytes, width, height, 1);
        move |x, y| pixels[usize::try_from(y * width + x).expect("a pixel")]
    }

    fn manual_question_window(
        scratch: &Directory,
        requests: ManualTerminals,
    ) -> seeddesk_app_file_browser::shell::test::TestWindow<Explorer> {
        manual_question_window_for(scratch, requests, Asking::OpenFile, false)
    }

    fn manual_question_window_for(
        scratch: &Directory,
        requests: ManualTerminals,
        asking: Asking,
        selection_receipts: bool,
    ) -> seeddesk_app_file_browser::shell::test::TestWindow<Explorer> {
        use seeddesk_app_file_browser::shell::test::{TestWindow, CTRL};
        let mut asked = question(asking);
        asked.selection_receipts = selection_receipts;
        asked.folder = scratch.path.as_os_str().as_bytes().to_vec();
        asked.multiple = true;
        asked.choices = vec![encoding(), read_only()];
        let chooser = fixture_panel_for(&asked, Text::new().unwrap(), None, None);
        let mut answer = Answering::new(asked, "file-chooser:abcd".into(), chooser);
        answer.executor = TerminalExecutor::Manual(requests);
        answer.resized(640, 480);
        let mut window = TestWindow::open(
            seeddesk_app_ui::this_application!(),
            shell::Window::new("Open", 640, 480),
            |desk, window| {
                Explorer::start(desk, window, Browser::Answering(Box::new(answer))).unwrap()
            },
        );
        window.chord(CTRL, seeddesk_app_file_browser::shell::Keysym::a);
        window
    }

    #[test]
    fn a_refused_terminal_start_retires_the_export_custody() {
        use seeddesk_app_ui::clipboard::ContentRetirement;
        seeddesk_app_ui::retirement::finish_retirements_for_test();
        let scratch = Directory::new("chooser-retained-terminal-refusal");
        let asked = question(Asking::OpenFile);
        let chooser = fixture_panel_for(&asked, Text::new().unwrap(), Some(&scratch.path), None);
        let mut answer = Answering::new(asked, "file-chooser:abcd".into(), chooser);
        let terminals = ManualTerminals::default();
        answer.executor = TerminalExecutor::Manual(terminals.clone());
        answer.uncertain = true;
        let cleanup = ContentRetirement::acquire().unwrap().into_shared();
        let others: Vec<_> = (0..7)
            .map(|_| ContentRetirement::acquire().unwrap())
            .collect();
        assert!(ContentRetirement::acquire().is_none());
        answer.start_retained_confirmation(
            Terminal::Choose {
                ticket: answer.ticket.clone(),
                paths: vec![path_bytes(&scratch.join("one")).unwrap()],
                choices: Vec::new(),
                filter: 0,
                replacing: Vec::new(),
                receipt_kind: None,
            },
            Some(cleanup),
        );
        assert!(terminals.borrow().is_empty());
        seeddesk_app_ui::retirement::finish_retirements_for_test();
        assert!(ContentRetirement::acquire().is_some());
        drop(others);
    }

    #[test]
    fn a_long_terminal_answer_stays_raw_until_the_worker_and_retains_its_admission() {
        use seeddesk_app_file_browser::file_question::SelectionKind;
        use seeddesk_app_ui::clipboard::ContentRetirement;
        seeddesk_app_ui::retirement::finish_retirements_for_test();
        let cleanup = ContentRetirement::acquire().unwrap().into_shared();
        let others: Vec<_> = (0..7)
            .map(|_| ContentRetirement::acquire().unwrap())
            .collect();
        let paths: Vec<_> = (0..1025)
            .rev()
            .map(|index| PathBuf::from(format!("/selection/{index:04}/{}", "x".repeat(256))))
            .chain([PathBuf::new(), PathBuf::from("/invalid\0path")])
            .collect();
        let allocation = paths.as_ptr();
        let expected = paths
            .iter()
            .filter_map(|path| path_bytes(path))
            .collect::<Vec<_>>();
        let fallback = PathBuf::from("/fallback");
        let replacing = vec![PathBuf::from("/approved"), PathBuf::from("/bad\0approval")];
        let approvals = replacing.as_ptr();
        let terminals = ManualTerminals::default();
        let executor = TerminalExecutor::Manual(terminals.clone());
        let _reply = executor.start_request(TerminalRequest::new(
            Terminal::ChoosePaths {
                ticket: "file-chooser:long".into(),
                paths,
                fallback: fallback.clone(),
                choices: vec![("encoding".into(), "utf8".into())],
                filter: 3,
                replacing,
                receipt_kind: Some(SelectionKind::File),
            },
            Some(cleanup),
        ));
        let (request, _send) = terminals.borrow_mut().remove(0);
        let Terminal::ChoosePaths {
            paths,
            replacing,
            fallback: pending_fallback,
            ..
        } = request.get()
        else {
            panic!("the window hands off raw paths without encoding them")
        };
        assert_eq!(paths.as_ptr(), allocation);
        assert_eq!(replacing.as_ptr(), approvals);
        assert_eq!(pending_fallback, &fallback);
        assert!(ContentRetirement::acquire().is_none());

        let request = request.prepare();
        let Terminal::Choose {
            ticket,
            paths,
            choices,
            filter,
            replacing,
            receipt_kind,
        } = request.get()
        else {
            panic!("the worker prepares the terminal protocol payload")
        };
        assert_eq!(ticket, "file-chooser:long");
        assert_eq!(paths, &expected);
        assert_eq!(choices, &vec![("encoding".into(), "utf8".into())]);
        assert_eq!(*filter, 3);
        assert_eq!(replacing, &vec![b"/approved".to_vec()]);
        assert_eq!(*receipt_kind, Some(SelectionKind::File));
        assert!(ContentRetirement::acquire().is_none());
        assert!(matches!(
            request.get().run(),
            Err(portal_chooser::Failure::OwnedRefused(_))
        ));
        drop(request);
        seeddesk_app_ui::retirement::finish_retirements_for_test();
        assert!(ContentRetirement::acquire().is_some());
        drop(others);
    }

    #[test]
    fn terminal_worker_uses_the_fixed_fallback_only_when_no_path_can_be_encoded() {
        for paths in [
            Vec::new(),
            vec![PathBuf::new(), PathBuf::from("/bad\0path")],
        ] {
            let request = TerminalRequest::Ordinary(Terminal::ChoosePaths {
                ticket: "file-chooser:fallback".into(),
                paths,
                fallback: PathBuf::from("/fixed-choice"),
                choices: Vec::new(),
                filter: 0,
                replacing: Vec::new(),
                receipt_kind: None,
            })
            .prepare();
            let Terminal::Choose { paths, .. } = request.get() else {
                panic!("a prepared filesystem answer")
            };
            assert_eq!(paths, &vec![b"/fixed-choice".to_vec()]);
        }
    }

    #[test]
    fn the_host_submits_the_complete_worker_answer_in_display_order() {
        use seeddesk_app_file_browser::{
            app::Request,
            listing_model::{Configuration, Handle, Query},
            listing_worker::{self, Replies, Reply, Response},
            shell::test::TestWindow,
            worker::Event,
        };
        for (asking, purpose, kind) in [
            (Asking::OpenFile, Purpose::Open, files::Kind::File),
            (Asking::OpenFolder, Purpose::Folder, files::Kind::Directory),
        ] {
            let scratch = Directory::new("chooser-worker-host-answer");
            let mut browser = seeddesk_app_file_browser::app::App::new(
                Text::new().unwrap(),
                scratch.path.clone(),
                scratch.path.clone(),
            );
            browser.take_requests();
            let mut entries = Vec::new();
            for index in 0..79 {
                let name = format!("entry-{index:03}");
                entries.push(files::Entry {
                    path: scratch.join(&name),
                    name,
                    kind,
                    link: false,
                    size: 1,
                    total: None,
                    modified: None,
                    preview_revision: None,
                    executable: false,
                    facts: files::Facts::Known,
                });
            }
            browser.sort = files::Sort::new(files::Column::Name, false);
            let model = Handle::from_source(
                entries,
                Query {
                    sort: browser.sort,
                    ..Default::default()
                },
                Configuration {
                    page_bytes: 16384,
                    page_rows: 32,
                },
                None,
                &mut || false,
            )
            .unwrap();
            let replies = Replies::default();
            replies.replace(Response {
                identity: browser.listing_identity().unwrap(),
                result: Ok(Reply::Window(model.window(0, &mut || false).unwrap())),
            });
            browser.worker_event(Event::ListingReady(replies));
            let mut chooser = Chooser::in_window(browser, purpose);
            chooser.answer_several(true);
            chooser.lay_out(Rect::new(0, 0, 640, 480));
            chooser.browser.key(
                Key::Character,
                seeddesk_ui::TextFieldModifiers {
                    control: true,
                    ..Default::default()
                },
                Some("a"),
            );
            let complete = |chooser: &mut Chooser| {
                let command = chooser
                    .take_requests()
                    .into_iter()
                    .find_map(|request| {
                        if let Request::Listing(commands) = request {
                            commands.take()
                        } else {
                            None
                        }
                    })
                    .unwrap();
                let response = listing_worker::execute(&command, &|| false).unwrap();
                command.replies.replace(response);
                chooser.worker_event(Event::ListingReady(command.replies));
            };
            complete(&mut chooser);
            assert_eq!(chooser.confirm(), Outcome::Nothing);
            complete(&mut chooser);
            let terminals = ManualTerminals::default();
            let mut asked = question(asking);
            asked.multiple = true;
            let mut answer = Answering::new(asked, "file-chooser:abcd".into(), chooser);
            answer.executor = TerminalExecutor::Manual(terminals.clone());
            answer.resized(640, 480);
            let mut window = TestWindow::open(
                seeddesk_app_ui::this_application!(),
                shell::Window::new("Open", 640, 480),
                |desk, window| {
                    Explorer::start(desk, window, Browser::Answering(Box::new(answer))).unwrap()
                },
            );
            window.turn();
            let (request, _reply) = terminals.borrow_mut().remove(0);
            let Terminal::ChoosePaths { paths, .. } = request.get() else {
                panic!("the host leaves encoding to the terminal worker")
            };
            assert_eq!(paths.len(), 79);
            assert_eq!(paths[0], scratch.join("entry-078"));
            let request = request.prepare();
            let Terminal::Choose { paths, .. } = request.get() else {
                panic!("a filesystem answer")
            };
            let expected: Vec<_> = (0..79)
                .rev()
                .map(|index| path_bytes(&scratch.join(format!("entry-{index:03}"))).unwrap())
                .collect();
            assert_eq!(paths, &expected);
            assert_eq!(terminals.borrow().len(), 0);
            assert!(window.app().app.answering().unwrap().chooser.confirm_busy());
        }
    }

    #[test]
    fn native_close_retires_a_held_save_even_when_the_unsaved_network_question_is_canceled() {
        use seeddesk_app_file_browser::app::DialogKind;
        use seeddesk_app_file_browser::field_input::Host as _;
        use seeddesk_app_file_browser::worker::Event;
        for reply_before_cancel in [false, true] {
            let scratch = Directory::new("chooser-close-owned-save");
            std::fs::create_dir(scratch.join("target")).unwrap();
            std::os::unix::fs::symlink("target", scratch.join("via-link")).unwrap();
            let terminals = ManualTerminals::default();
            let mut window =
                manual_question_window_for(&scratch, terminals.clone(), Asking::SaveFile, false);
            window.app_mut().app.network.edit(false);
            window.type_text("work-server");
            assert_eq!(
                window.app().app.text_field().unwrap().field.text(),
                "work-server"
            );
            // Escape discards an unsubmitted draft; close only the panel (as when leaving a network
            // location) so native close still sees unsaved settings.
            window.app_mut().app.network.close_panel();
            assert!(!window.app().app.network.panel_open());
            let name = window.app().app.answering().unwrap().chooser.layout().name;
            window.click_in(name);
            assert!(window.app().app.answering().unwrap().chooser.naming());
            // Ordinary local paths are checked inline; a symlink ancestor (`via-link/...`) forces
            // the worker route without needing a remote mount.
            let name = "via-link/fresh.txt";
            let chosen = scratch.join(name);
            assert!(
                seeddesk_app_file_browser::network_locations_protocol::path_needs_worker(&chosen)
            );
            window.type_text(name);
            assert_eq!(window.app().app.text_field().unwrap().field.text(), name);
            assert_eq!(
                window.app().app.answering().unwrap().chooser.would_choose(),
                Some(Chosen::Path(chosen.clone()))
            );
            assert!(window
                .app()
                .app
                .answering()
                .unwrap()
                .chooser
                .confirm_enabled());
            let (commands, held) = std::sync::mpsc::channel();
            let _original_worker = std::mem::replace(&mut window.app_mut().commands, commands);
            window.press_key(Key::Enter);
            let (old, path) = held
                .try_iter()
                .find_map(|request| match request {
                    crate::Request::InspectOwnedPath { request, path } => Some((request, path)),
                    _ => None,
                })
                .expect("the actual Save key starts an owned inspection");
            assert_eq!(path, chosen);
            assert!(
                !window
                    .app()
                    .app
                    .answering()
                    .unwrap()
                    .chooser
                    .confirm_enabled(),
                "the held inspection still owns the Save when native close begins"
            );
            assert!(terminals.borrow().is_empty());
            window.ask_to_close();
            assert!(matches!(
                window.app().app.dialog.as_ref().map(|dialog| &dialog.kind),
                Some(DialogKind::NetworkClose)
            ));
            assert!(window
                .app()
                .app
                .answering()
                .unwrap()
                .chooser
                .would_choose()
                .is_none());
            let reply = || Event::OwnedPathInspected {
                request: old,
                path: path.clone(),
                exists: Ok(false),
                directory: false,
            };
            if reply_before_cancel {
                window.app_mut().app.worker_event(reply());
                window.turn();
            }
            assert!(
                terminals.borrow().is_empty(),
                "no choice can pass the close question"
            );
            window.press_key(Key::Escape);
            assert!(window.app().app.dialog.is_none());
            assert!(!window.app().app.network.panel_open());
            if !reply_before_cancel {
                window.app_mut().app.worker_event(reply());
                window.turn();
            }
            assert!(
                terminals.borrow().is_empty(),
                "canceling close never restores the old Save gesture"
            );
            assert!(window.is_open(window.window()));
            assert!(window
                .app()
                .app
                .answering()
                .unwrap()
                .chooser
                .confirm_enabled());
            window.press_key(Key::Enter);
            let fresh = held
                .try_iter()
                .find_map(|request| match request {
                    crate::Request::InspectOwnedPath {
                        request,
                        path: found,
                    } if found == path => Some(request),
                    _ => None,
                })
                .expect("a fresh Save gesture can be admitted");
            assert_ne!(fresh, old);
            window
                .app_mut()
                .app
                .worker_event(Event::OwnedPathInspected {
                    request: fresh,
                    path: path.clone(),
                    exists: Ok(false),
                    directory: false,
                });
            window.turn();
            let (request, response) = terminals.borrow_mut().remove(0);
            let request = request.prepare();
            assert!(
                matches!(request.get(), Terminal::Choose { paths, .. } if *paths == vec![path_bytes(&path).unwrap()])
            );
            response
                .send(Err(portal_chooser::Failure::Refused(
                    "fixture completion".into(),
                )))
                .unwrap();
            window.turn();
        }
    }

    #[test]
    fn receipt_opt_in_tracks_the_actual_selected_question_and_defers_filesystem_work() {
        use seeddesk_app_file_browser::file_question::SelectionKind;
        for (asking, expected) in [
            (Asking::OpenFile, SelectionKind::File),
            (Asking::OpenFolder, SelectionKind::Directory),
        ] {
            let scratch = Directory::new("chooser-receipt-question");
            seeddesk_atomic_file::write(scratch.join("one"), b"file").unwrap();
            let requests = ManualTerminals::default();
            let mut window = manual_question_window_for(&scratch, requests.clone(), asking, true);
            window.press_key(Key::Enter);
            let (request, reply) = requests.borrow_mut().remove(0);
            let request = request.prepare();
            let Terminal::Choose {
                paths,
                receipt_kind,
                ..
            } = request.get()
            else {
                panic!("one deliberate acceptance");
            };
            assert_eq!(*receipt_kind, Some(expected));
            assert_eq!(
                paths,
                &vec![path_bytes(&if asking == Asking::OpenFolder {
                    scratch.path.clone()
                } else {
                    scratch.join("one")
                })
                .unwrap()]
            );
            assert!(window.app().app.answering().unwrap().chooser.confirm_busy());
            // No capture runs on this window tick. The typed question reaches
            // the existing terminal worker, which will reject a wrong kind.
            reply
                .send(Err(portal_chooser::Failure::Refused("not acquired".into())))
                .unwrap();
            window.turn();
            assert!(!window.app().app.answering().unwrap().chooser.confirm_busy());
        }
    }

    #[test]
    fn an_unanswered_append_keeps_confirm_enabled_and_starts_a_fresh_transfer() {
        let scratch = Directory::new("chooser-unanswered-append");
        seeddesk_atomic_file::write(scratch.join("one"), b"file").unwrap();
        let requests = ManualTerminals::default();
        let mut window = manual_question_window(&scratch, requests.clone());
        let id = window.window();
        let mut begins = Vec::new();
        for attempt in 0..2 {
            window.press_key(Key::Enter);
            assert_eq!(
                requests.borrow().len(),
                1,
                "Confirm accepts a fresh attempt"
            );
            let (request, reply) = requests.borrow_mut().remove(0);
            let request = request.prepare();
            let Terminal::Choose {
                ticket,
                paths,
                choices,
                filter,
                replacing,
                receipt_kind,
            } = request.get()
            else {
                panic!("the selection is submitted")
            };
            assert_eq!(*receipt_kind, None);
            let result = portal_chooser::choose_with(
                ticket,
                paths,
                choices,
                *filter,
                replacing,
                |body| {
                    let call: serde_json::Value = serde_json::from_slice(body).unwrap();
                    let op = &call["operation"];
                    let transfer = op["transfer"].as_str().unwrap_or("");
                    let response = match op["operation"].as_str().unwrap() {
                        "capabilities" => {
                            serde_json::json!({"result":"capabilities","version":1,"paged_selection":true})
                        }
                        "begin" => {
                            begins.push(transfer.to_owned());
                            serde_json::json!({"result":"pending","version":1,"transfer":transfer})
                        }
                        "append" if attempt == 0 => {
                            return Err(
                                seeddesk_app_file_browser::desktop_service::NoAnswer::StillWorking(
                                    "unanswered Append".into(),
                                ),
                            )
                        }
                        "append" => {
                            serde_json::json!({"result":"acknowledged","version":1,"transfer":transfer,"sequence":op["sequence"]})
                        }
                        "submit" => {
                            serde_json::json!({"result":"pending","version":1,"transfer":transfer})
                        }
                        "status" => serde_json::json!({"result":"accepted","version":1}),
                        other => panic!("unexpected selection call {other}"),
                    };
                    Ok(serde_json::to_vec(&response).unwrap())
                },
            );
            if attempt == 0 {
                assert!(matches!(
                    result,
                    Err(portal_chooser::Failure::Refused(_)
                        | portal_chooser::Failure::OwnedRefused(_))
                ));
            } else {
                assert_eq!(result, Ok(()));
            }
            reply.send(result).unwrap();
            window.turn();
            if attempt == 0 {
                assert!(window.is_open(id));
                let answer = window.app().app.answering().unwrap();
                assert!(!answer.uncertain);
                assert!(!answer.chooser.confirm_busy());
            } else {
                assert!(!window.is_open(id));
            }
        }
        assert_eq!(begins.len(), 2);
        assert_ne!(begins[0], begins[1]);
    }

    #[test]
    fn refused_answers_keep_the_selection_and_retry_only_after_a_confirmed_refusal() {
        let scratch = Directory::new("chooser-answer");
        for index in 0..33 {
            seeddesk_atomic_file::write(scratch.join(format!("file-{index:02}")), b"file").unwrap();
        }
        let requests = ManualTerminals::default();
        let mut window = manual_question_window(&scratch, requests.clone());
        let id = window.window();
        let selected = window
            .app()
            .app
            .selections()
            .map(|row| row.path.clone())
            .collect::<Vec<_>>();
        assert_eq!(selected.len(), 33);
        window.press_key(Key::Enter);
        assert!(window.is_open(id));
        assert!(window.app().app.answering().unwrap().chooser.confirm_busy());
        window.press_key(Key::Enter);
        assert_eq!(requests.borrow().len(), 1);
        let (request, reply) = requests.borrow_mut().remove(0);
        let request = request.prepare();
        let Terminal::Choose { paths, choices, .. } = request.get() else {
            panic!("the selection is submitted")
        };
        assert_eq!(
            paths,
            &selected
                .iter()
                .map(|path| path_bytes(path).unwrap())
                .collect::<Vec<_>>()
        );
        assert_eq!(
            choices,
            &vec![
                ("encoding".into(), "utf8".into()),
                ("readonly".into(), "false".into())
            ]
        );
        reply
            .send(Err(portal_chooser::Failure::Refused(
                "The chosen file disappeared. Try again.".into(),
            )))
            .unwrap();
        window.turn();
        assert!(window.is_open(id));
        let answer = window.app().app.answering().unwrap();
        assert!(!answer.chooser.confirm_busy());
        assert_eq!(answer.chooser.browser.directory, scratch.path);
        assert_eq!(answer.chooser.active_filter(), 0);
        assert_eq!(
            answer.chooser.browser.notice.text(),
            "The chosen file disappeared. Try again."
        );
        assert_eq!(
            answer
                .chooser
                .browser
                .selections()
                .map(|row| row.path.clone())
                .collect::<Vec<_>>(),
            selected
        );
        window
            .app_mut()
            .app
            .answering_mut()
            .unwrap()
            .question
            .choices[0]
            .selected = "latin1".into();
        window.press_key(Key::Enter);
        let (request, reply) = requests.borrow_mut().remove(0);
        let request = request.prepare();
        assert!(
            matches!(request.get(),Terminal::Choose { choices, .. } if choices[0].1 == "latin1")
        );
        reply.send(Ok(())).unwrap();
        window.turn();
        assert!(!window.is_open(id));
        assert!(
            requests.borrow().is_empty(),
            "successful closing sends no cancellation"
        );
    }

    #[test]
    fn cancel_closes_immediately_during_pending_refused_or_uncertain_answers_and_is_sent_once() {
        for outcome in [None, Some(false), Some(true)] {
            let scratch = Directory::new("chooser-cancel");
            seeddesk_atomic_file::write(scratch.join("file"), b"file").unwrap();
            let requests = ManualTerminals::default();
            let mut window = manual_question_window(&scratch, requests.clone());
            let id = window.window();
            window.press_key(Key::Enter);
            let (_, reply) = requests.borrow_mut().remove(0);
            if let Some(uncertain) = outcome {
                let failure = if uncertain {
                    portal_chooser::Failure::Uncertain("The answer was not confirmed.".into())
                } else {
                    portal_chooser::Failure::Refused("The selection could not be accepted.".into())
                };
                reply.send(Err(failure)).unwrap();
                window.turn();
                if uncertain {
                    window.press_key(Key::Enter);
                    assert!(
                        requests.borrow().is_empty(),
                        "an uncertain terminal request is never duplicated"
                    );
                }
                assert!(window.is_open(id));
            }
            window.press_key(Key::Escape);
            assert!(!window.is_open(id));
            assert_eq!(requests.borrow().len(), 1);
            assert!(matches!(
                requests.borrow()[0].0.get(),
                Terminal::Cancel { .. }
            ));
        }
    }

    #[test]
    fn every_question_is_reachable_at_the_supported_minimum_and_larger_text() {
        use seeddesk_ui::appearance::{self, Snapshot, TextSize};
        struct Restore;
        impl Drop for Restore {
            fn drop(&mut self) {
                appearance::adopt(Snapshot::default());
            }
        }
        let _restore = Restore;
        let scratch = Directory::new("minimum-chooser");
        for percent in [100, 130] {
            let mut snapshot = Snapshot::default();
            snapshot.preferences.text_size = TextSize::from_percent(percent);
            appearance::adopt(snapshot);
            for asking in [Asking::OpenFile, Asking::SaveFile, Asking::OpenFolder] {
                for count in [0, 1, 7, 16] {
                    let mut asked = question(asking);
                    asked.folder = scratch.path.as_os_str().as_bytes().to_vec();
                    asked.choices = questions(count);
                    let chooser = fixture_panel_for(&asked, Text::new().unwrap(), None, None);
                    let mut answer = Answering::new(asked, String::new(), chooser);
                    answer.resized(480, 320);
                    let footer = (
                        answer.chooser.layout().confirm,
                        answer.chooser.layout().cancel,
                    );
                    let window = answer.chrome().window;
                    assert!(!footer.0.is_empty() && !footer.1.is_empty());
                    assert_eq!(footer.0.intersect(window), footer.0);
                    assert_eq!(footer.1.intersect(window), footer.1);
                    assert!(
                        seeddesk_app_file_browser::layout::table(&answer.chooser.browser).visible
                            >= 1,
                        "{percent} {asking:?} {count}"
                    );
                    for index in 0..count {
                        answer.strip.focused = Some(index);
                        answer.strip.reveal = true;
                        answer.lay_out();
                        let chrome = answer.chrome();
                        let area = chrome.choices[index];
                        assert!(
                            !area.control.is_empty(),
                            "{percent} {asking:?} {count} {index}"
                        );
                        assert_eq!(area.control.intersect(chrome.body), area.control);
                        assert!(area.control.bottom() <= footer.0.y);
                        assert_eq!(
                            (
                                answer.chooser.layout().confirm,
                                answer.chooser.layout().cancel
                            ),
                            footer
                        );
                        let (x, y) = middle(area.control);
                        let words = payload(&answer.scene(), x, y).unwrap();
                        assert!(words.nodes.iter().any(|node| node
                            .label
                            .contains(&answer.question.choices[index].label)));
                        if !answer.question.choices[index].is_yes_or_no() {
                            answer.strip.open(index, &chrome, &answer.question.choices);
                            let (_, list) = answer
                                .strip
                                .open_list(&chrome, &answer.question.choices)
                                .unwrap();
                            assert_eq!(
                                Rect::from(list.frame).intersect(window),
                                Rect::from(list.frame)
                            );
                            answer.strip.close();
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn the_body_scrollbar_and_small_touchpad_packets_reach_the_last_question() {
        let scratch = Directory::new("chooser-body-scroll");
        let mut asked = question(Asking::SaveFile);
        asked.folder = scratch.path.as_os_str().as_bytes().to_vec();
        asked.choices = questions(16);
        let chooser = fixture_panel_for(&asked, Text::new().unwrap(), None, None);
        let mut answer = Answering::new(asked, String::new(), chooser);
        answer.resized(480, 320);
        let chrome = answer.chrome();
        assert!(chrome.bar.is_shown());
        let before = answer.strip.view.offset();
        for _ in 0..10 {
            answer.strip.view.wheel(
                seeddesk_app_file_browser::scroll_view::Wheel::pixels(0.2),
                choice_stride() as usize,
                1.0,
                chrome.extent,
            );
        }
        assert!(answer.strip.view.offset() > before);
        let (x, y) = middle(chrome.bar.thumb);
        assert!(answer.strip.view.press(chrome.bar, x, y, chrome.extent));
        answer.strip.view.drag(
            chrome.bar,
            x,
            f64::from(chrome.bar.track.bottom() + 100),
            chrome.extent,
        );
        answer.strip.view.release();
        answer.lay_out();
        assert!(!answer.chrome().choices[15].control.is_empty());
        let before = answer
            .question
            .choices
            .iter()
            .map(|c| c.selected.clone())
            .collect::<Vec<_>>();
        answer.strip.focused = Some(1);
        answer.strip.reveal = true;
        answer.lay_out();
        let chrome = answer.chrome();
        let (x, y) = middle(chrome.choices[1].control);
        assert!(answer.strip.press(&chrome, &answer.question.choices, x, y));
        answer.resized(720, 320);
        let resized = answer.chrome();
        answer
            .strip
            .release(&resized, &mut answer.question.choices, x, y);
        assert_eq!(
            answer
                .question
                .choices
                .iter()
                .map(|c| c.selected.clone())
                .collect::<Vec<_>>(),
            before
        );
        let chrome = answer.chrome();
        let (x, y) = middle(chrome.choices[1].control);
        assert!(answer.strip.press(&chrome, &answer.question.choices, x, y));
        answer.appearance_changed();
        let chrome = answer.chrome();
        answer
            .strip
            .release(&chrome, &mut answer.question.choices, x, y);
        assert_eq!(
            answer
                .question
                .choices
                .iter()
                .map(|c| c.selected.clone())
                .collect::<Vec<_>>(),
            before
        );
    }

    #[test]
    fn tab_reveals_each_question_and_returns_to_the_browser() {
        use seeddesk_app_file_browser::shell::test::TestWindow;
        let scratch = Directory::new("chooser-tab-reveal");
        let mut asked = question(Asking::OpenFile);
        asked.folder = scratch.path.as_os_str().as_bytes().to_vec();
        asked.choices = questions(16);
        let chooser = fixture_panel_for(&asked, Text::new().unwrap(), None, None);
        let mut answer = Answering::new(asked, String::new(), chooser);
        answer.resized(480, 320);
        let mut window = TestWindow::open(
            seeddesk_app_ui::this_application!(),
            shell::Window::new("Open", 480, 320),
            |desk, window| {
                Explorer::start(desk, window, Browser::Answering(Box::new(answer))).unwrap()
            },
        );
        for index in 0..16 {
            window.press_key(Key::Tab);
            let answer = window.app().app.answering().unwrap();
            assert_eq!(answer.strip.focused, Some(index));
            let chrome = answer.chrome();
            assert!(!chrome.choices[index].control.is_empty());
            assert_eq!(
                chrome.choices[index].control.intersect(chrome.body),
                chrome.choices[index].control
            );
        }
        window.press_key(Key::Tab);
        let answer = window.app().app.answering().unwrap();
        assert_eq!(answer.strip.focused, None);
        assert_eq!(answer.strip.view.offset(), 0);
        assert!(!answer.chooser.layout().browser.is_empty());
    }

    fn kinds(count: usize) -> Vec<Filter> {
        (0..count)
            .map(|at| Filter {
                label: format!("Kind {at} (*.f{at:02})"),
                rules: vec![(0, format!("*.f{at:02}"))],
            })
            .collect()
    }

    /// A question standing in a window of its own, as the desktop opens it.
    fn question_window(
        asked: Question,
        (width, height): (i32, i32),
        prepare: impl FnOnce(&mut Answering),
    ) -> seeddesk_app_file_browser::shell::test::TestWindow<Explorer> {
        use seeddesk_app_file_browser::shell::test::TestWindow;
        let chooser = fixture_panel_for(&asked, Text::new().unwrap(), None, None);
        let mut answer = Answering::new(asked, "file-chooser:abcd".into(), chooser);
        answer.executor = TerminalExecutor::Manual(ManualTerminals::default());
        prepare(&mut answer);
        answer.resized(width, height);
        TestWindow::open(
            seeddesk_app_ui::this_application!(),
            shell::Window::new("Question", width, height),
            |desk, window| {
                Explorer::start(desk, window, Browser::Answering(Box::new(answer))).unwrap()
            },
        )
    }

    #[test]
    fn tab_leaves_the_questions_for_the_rest_of_a_save_window_and_comes_back() {
        use seeddesk_app_file_browser::shell::{test::SHIFT, Application as _, Keysym};
        let scratch = Directory::new("chooser-save-tab-ring");
        scratch.write("one.f00", "kept");
        let mut asked = question(Asking::SaveFile);
        asked.folder = scratch.path.as_os_str().as_bytes().to_vec();
        asked.name = "report".into();
        asked.filters = kinds(5);
        asked.choices = vec![encoding(), read_only()];
        let mut window = question_window(asked, (900, 640), |_| {});
        // The name, the list of kinds, and which question has the keys; with
        // none of them, the files have.
        let standing = |window: &seeddesk_app_file_browser::shell::test::TestWindow<Explorer>| {
            let answer = window.app().app.answering().unwrap();
            (
                answer.chooser.name_has_keys(),
                answer.chooser.filter_has_keys(),
                answer.strip.focused,
            )
        };
        let ring = [
            (true, false, None),
            (false, false, None),
            (false, true, None),
            (false, false, Some(0)),
            (false, false, Some(1)),
        ];
        assert_eq!(standing(&window), ring[0]);
        for at in 1..=ring.len() {
            window.press_key(Key::Tab);
            assert_eq!(standing(&window), ring[at % ring.len()], "step {at}");
        }
        for at in (0..ring.len()).rev() {
            window.chord(SHIFT, Keysym::Tab);
            assert_eq!(standing(&window), ring[at], "back to {at}");
        }
        // The name is typed in again once Tab came back to it.
        let id = window.window();
        assert!(window.app_mut().fields(id).is_some());
        window.type_text("final");
        let answer = window.app().app.answering().unwrap();
        assert_eq!(answer.chooser.name.text(), "final");
        assert_eq!(answer.question.choices[0].selected, "utf8");
    }

    #[test]
    fn tab_goes_on_from_the_questions_to_a_places_retry() {
        let mut asked = question(Asking::OpenFile);
        asked.choices = vec![read_only()];
        asked.places.push(portal_chooser::Place {
            label: "Recent files".into(),
            when_empty: "No recent files".into(),
            items: Vec::new(),
        });
        asked.place_sources.push(portal_chooser::PlaceSource {
            place: 0,
            status: Some("Drive is offline".into()),
            retry: true,
            busy: false,
            revision: 1,
        });
        let mut window = question_window(asked, (900, 640), |answer| {
            answer.chooser.show_place(0);
        });
        let retry = |window: &mut seeddesk_app_file_browser::shell::test::TestWindow<Explorer>| {
            let answer = window.app().app.answering().unwrap();
            let area = answer.chooser.layout().place_retry;
            let found = answer.inventory(4096);
            let node = found
                .nodes
                .iter()
                .find(|node| node.is_rect(area.x, area.y, area.width, area.height))
                .expect("Retry");
            (node.interaction.focused, answer.strip.focused)
        };
        assert_eq!(retry(&mut window), (Some(false), None));
        for expected in [
            (Some(true), None),
            (Some(false), Some(0)),
            (Some(false), None),
            (Some(true), None),
        ] {
            window.press_key(Key::Tab);
            assert_eq!(retry(&mut window), expected);
        }
    }

    #[test]
    fn the_list_of_kinds_opens_over_the_questions_and_answers_there() {
        let scratch = Directory::new("chooser-kinds-over-questions");
        scratch.write("one.f00", "kept");
        scratch.write("two.f02", "kept");
        let mut asked = question(Asking::SaveFile);
        asked.folder = scratch.path.as_os_str().as_bytes().to_vec();
        asked.name = "report".into();
        asked.filters = kinds(12);
        asked.choices = vec![encoding(), read_only(), encoding(), read_only()];
        let mut window = question_window(asked, (900, 640), |_| {});
        let (x, y) = middle(
            window
                .app()
                .app
                .answering()
                .unwrap()
                .chooser
                .layout()
                .filter_box,
        );
        window.click(x, y);
        let answer = window.app().app.answering().unwrap();
        assert!(answer.questions_have_keys());
        let list = answer
            .chooser
            .layout()
            .filter_options
            .expect("an open list");
        let chrome = answer.chrome();
        let covered = chrome
            .choices
            .iter()
            .flat_map(|area| [area.label, area.control])
            .map(|area| area.intersect(list.frame.into()))
            .find(|area| !area.is_empty())
            .expect("the list stands over a question");
        let before = answer.question.choices.clone();
        let (x, y) = middle(covered);
        let picture = window.frame();
        let row = combobox::option(&list, 0).unwrap();
        assert_eq!(
            picture.at(row.x + 2, row.centre_y()),
            theme::row_selected(),
            "the list is in front"
        );

        window.move_to(x, y);
        let answer = window.app().app.answering().unwrap();
        assert_eq!(answer.hovered(&answer.chrome()), None);
        let words = answer.inspect(x, y).unwrap();
        assert!(
            words.nodes.iter().any(|node| node.role == "menu"),
            "{words:?}"
        );
        let third = combobox::option(&list, 2).unwrap();
        let (x, y) = middle(third);
        window.click(x, y);
        let answer = window.app().app.answering().unwrap();
        assert_eq!(answer.chooser.active_filter(), 2);
        assert_eq!(answer.chooser.name.text(), "report.f02");
        assert_eq!(answer.question.choices, before);
        assert!(!answer.questions_have_keys());

        // A press on a question while the list is open only closes the list.
        let (x, y) = middle(answer.chooser.layout().filter_box);
        let check = answer.chrome().choices[3].control;
        window.click(x, y);
        let (x, y) = middle(check);
        let open = window.app().app.answering().unwrap();
        assert!(open.chooser.filter_list_open());
        assert!(!open.chooser.filter_list_holds(x, y));
        window.click(x, y);
        let answer = window.app().app.answering().unwrap();
        assert!(!answer.chooser.filter_list_open());
        assert_eq!(answer.question.choices, before);
        window.click(x, y);
        let answer = window.app().app.answering().unwrap();
        assert_ne!(answer.question.choices, before);
    }

    #[test]
    fn a_german_save_window_keeps_its_words_its_list_and_its_waiting_verb_apart() {
        use seeddesk_app_file_browser::regional::{self, Language, Preferences};
        let german = Preferences {
            language: Language::German,
            ..Default::default()
        };
        let scratch = Directory::new("chooser-german");
        scratch.write("bericht.f00", "kept");
        regional::with_preferences(&german, || {
            for asking in [Asking::SaveFile, Asking::OpenFolder] {
                let mut asked = question(asking);
                asked.title = "Speichern unter".into();
                asked.accept = "Ausgewählte Bilder speichern".into();
                asked.folder = scratch.path.as_os_str().as_bytes().to_vec();
                asked.name = "bericht".into();
                asked.filters = kinds(8);
                let mut window = question_window(asked, (900, 640), |_| {});
                window.with(|explorer, _| {
                    let answer = explorer.app.answering_mut().unwrap();
                    answer.chooser.set_confirm_busy(true);
                });
                window.repaint();
                let answer = window.app().app.answering().unwrap();
                let layout = answer.chooser.layout();
                let (column, word) = if asking == Asking::SaveFile {
                    (layout.name_label, "Name")
                } else {
                    (layout.answer_label, "Folder")
                };
                let word = seeddesk_app_file_browser::localization::text(word);
                let text = &answer.chooser.browser.text;
                assert!(
                    text.measure(word, theme::text_size()) < column.width,
                    "{word}"
                );
                assert!(answer.chooser.confirm_busy());
                let verb = &answer.question.accept;
                assert!(text.measure(verb, theme::text_size()) < layout.confirm.width);
            }
        });
    }

    #[test]
    fn a_question_naming_no_folder_starts_where_the_caller_stands_or_at_home() {
        let scratch = Directory::new("chooser-empty-folder");
        let mut asked = question(Asking::OpenFile);
        asked.folder = Vec::new();
        let kept = crate::Kept::default();
        let started = super::panel_for(&asked, Text::new().unwrap(), Some(&scratch.path), &kept);
        assert_eq!(started.browser.directory, scratch.path);
        let home = super::panel_for(&asked, Text::new().unwrap(), None, &kept);
        assert_eq!(home.browser.directory, home.browser.home);
        asked.folder = b"/tmp".to_vec();
        let named = super::panel_for(&asked, Text::new().unwrap(), Some(&scratch.path), &kept);
        assert_eq!(named.browser.directory, Path::new("/tmp"));
    }

    #[test]
    fn the_window_names_its_files_its_fields_and_the_browsers_own_question() {
        let scratch = Directory::new("chooser-inventory");
        scratch.write("one.txt", "kept");
        let mut asked = question(Asking::SaveFile);
        asked.folder = scratch.path.as_os_str().as_bytes().to_vec();
        asked.name = "report".into();
        asked.choices = vec![read_only()];
        let mut window = question_window(asked, (900, 640), |_| {});
        let found = window.app().app.answering().unwrap().inventory(4096);
        assert!(found.nodes_complete);
        let named = |found: &seeddesk_app_ui::inventory::Inventory, id: &str| {
            found
                .nodes
                .iter()
                .find(|node| node.control_id.as_deref() == Some(id))
                .cloned()
        };
        let path = scratch.path.join("one.txt");
        let entry = path
            .as_os_str()
            .as_bytes()
            .iter()
            .fold(String::from("file-entry-"), |id, byte| {
                format!("{id}{byte:02x}")
            });
        if seeddesk_app_ui::inventory::is_semantic() {
            assert_eq!(named(&found, &entry).expect("the file").label, "one.txt");
        }
        let name = named(&found, "file-chooser-name").expect("the name field");
        assert_eq!(
            name.value,
            window
                .app()
                .app
                .answering()
                .unwrap()
                .chooser
                .name
                .inventory_value()
        );
        assert!(named(&found, "file-chooser-panel").is_some());

        // A question of the browser's own stands over everything else.
        window.press_key(Key::Tab);
        window.press_key(Key::Down);
        window.press_key(Key::Delete);
        let dialog = window.app().app.dialog.as_ref().expect("a question");
        let id = format!("dialog-{}", dialog.identity());
        let answer = window.app().app.answering().unwrap();
        assert!(answer.browser_is_modal());
        let found = answer.inventory(4096);
        assert_eq!(named(&found, &id).expect("the question").role, "dialog");
        assert!(named(&found, "file-chooser-panel").is_some());
        let check = found
            .nodes
            .iter()
            .find(|node| node.role == "checkbox" && node.label == "Read only")
            .expect("the asking program's question");
        assert!(
            !check.interaction.enabled,
            "it cannot be answered behind the browser's question"
        );
    }

    #[test]
    fn a_question_scrolled_half_out_shows_and_answers_its_visible_half() {
        let scratch = Directory::new("chooser-clipped-question");
        let mut window = scrolling_question_window(&scratch);
        window.with(|explorer, _| {
            let answer = explorer.app.answering_mut().unwrap();
            let chrome = answer.chrome();
            answer.strip.view.set(
                chrome.extent.content
                    - chrome.extent.viewport
                    - theme::button_height() as usize / 2,
                chrome.extent,
            );
            answer.lay_out();
        });
        window.repaint();
        let answer = window.app().app.answering().unwrap();
        let chrome = answer.chrome();
        let (index, whole, shown) = chrome
            .choices
            .iter()
            .enumerate()
            .map(|(index, area)| (index, area.control, chrome.shown(area.control)))
            .find(|(_, whole, shown)| !shown.is_empty() && whole != shown)
            .expect("a question half in sight");
        let cut_off = if whole.y < shown.y {
            shown.y - 1
        } else {
            shown.bottom()
        };
        assert!(whole.y <= cut_off && cut_off < whole.bottom());
        assert!(!chrome.shows_whole(index));
        let (x, _) = middle(whole);
        let inside = f64::from(shown.centre_y());
        assert_eq!(
            answer
                .strip
                .at(&chrome, &answer.question.choices, x, inside),
            Some(Hit::Control(index))
        );
        assert_eq!(
            answer
                .strip
                .at(&chrome, &answer.question.choices, x, f64::from(cut_off)),
            None,
            "what is cut off is not pressed"
        );
        let found = answer.inventory(4096);
        assert!(found.nodes.iter().any(|node| node.interaction.enabled
            && node.is_rect(shown.x, shown.y, shown.width, shown.height)));
        let picture = window.frame();
        assert!(
            picture.count_other_than(shown, theme::role_chrome()) > 0,
            "its visible half is drawn"
        );
    }

    #[test]
    fn the_question_bar_answers_the_pointer_and_shows_when_it_is_held() {
        let scratch = Directory::new("chooser-bar-look");
        let mut window = scrolling_question_window(&scratch);
        let bar = window.app().app.answering().unwrap().chrome().bar;
        let resting = window.frame().colours(bar.thumb);
        let (x, y) = middle(bar.thumb);
        window.move_to(x, y);
        let lit = window.frame().colours(bar.thumb);
        assert_ne!(lit, resting, "the bar lights under the pointer");
        window.press(BTN_LEFT);
        assert!(window.app().app.answering().unwrap().strip.view.held());
        window.release(BTN_LEFT);
        window.move_to(x - 200.0, 5.0);
        assert_eq!(window.frame().colours(bar.thumb), resting);
    }

    fn scrolling_question_window(
        scratch: &Directory,
    ) -> seeddesk_app_file_browser::shell::test::TestWindow<Explorer> {
        use seeddesk_app_file_browser::shell::test::TestWindow;
        let mut asked = question(Asking::OpenFile);
        asked.folder = scratch.path.as_os_str().as_bytes().to_vec();
        asked.choices = questions(16);
        let chooser = fixture_panel_for(&asked, Text::new().unwrap(), None, None);
        let mut answer = Answering::new(asked, String::new(), chooser);
        answer.resized(480, 320);
        TestWindow::open(
            seeddesk_app_ui::this_application!(),
            shell::Window::new("Open", 480, 320),
            |desk, id| Explorer::start(desk, id, Browser::Answering(Box::new(answer))).unwrap(),
        )
    }

    #[test]
    fn a_question_wheel_notch_moves_one_row_and_cannot_complete_a_held_press() {
        let scratch = Directory::new("chooser-pointer-scroll");
        let mut window = scrolling_question_window(&scratch);
        window.press_key(Key::Tab).press_key(Key::Tab);
        let answer = window.app().app.answering().unwrap();
        let control = answer.chrome().choices[1].control;
        let before = answer.question.choices.clone();
        let offset = answer.strip.view.offset();
        let (x, y) = middle(control);
        window
            .move_to(x, y)
            .press(BTN_LEFT)
            .wheel(1, false)
            .release(BTN_LEFT);
        let answer = window.app().app.answering().unwrap();
        assert_eq!(
            answer.strip.view.offset(),
            offset + choice_stride() as usize
        );
        assert_eq!(answer.question.choices, before);
        assert!(answer.strip.pressed.is_none());
    }

    #[test]
    fn browser_wheel_input_keeps_the_question_offset_and_one_visible_file_row() {
        let scratch = Directory::new("chooser-browser-scroll");
        for index in 0..40 {
            seeddesk_atomic_file::write(scratch.path.join(format!("file-{index:02}")), b"one")
                .unwrap();
        }
        let mut window = scrolling_question_window(&scratch);
        let answer = window.app().app.answering().unwrap();
        let browser = answer.chooser.layout().browser;
        let table = seeddesk_app_file_browser::layout::table(&answer.chooser.browser);
        let row = table.row(0);
        assert_eq!(row.intersect(browser), row);
        assert!(table.visible >= 1);
        let (x, y) = middle(row);
        window.move_to(x, y).wheel(1, false);
        let answer = window.app().app.answering().unwrap();
        assert_eq!(answer.strip.view.offset(), 0);
        assert!(answer.chooser.browser.scroll.offset() > 0);
    }

    #[test]
    fn reverse_tab_reveals_every_question_and_same_size_configure_keeps_scroll() {
        use seeddesk_app_file_browser::shell::{test::SHIFT, Keysym};
        let scratch = Directory::new("chooser-reverse-tab");
        let mut window = scrolling_question_window(&scratch);
        for index in (0..16).rev() {
            window.chord(SHIFT, Keysym::Tab);
            let answer = window.app().app.answering().unwrap();
            assert_eq!(answer.strip.focused, Some(index));
            let chrome = answer.chrome();
            assert!(!chrome.choices[index].control.is_empty());
            assert_eq!(
                chrome.choices[index].control.intersect(chrome.body),
                chrome.choices[index].control
            );
        }
        window.chord(SHIFT, Keysym::Tab);
        let chrome = window.app().app.answering().unwrap().chrome();
        let (x, y) = middle(chrome.bar.track);
        window.move_to(x, y).wheel(1, false);
        let offset = window.app().app.answering().unwrap().strip.view.offset();
        assert_eq!(offset, choice_stride() as usize);
        window.resize(480, 320);
        assert_eq!(
            window.app().app.answering().unwrap().strip.view.offset(),
            offset
        );
    }

    #[test]
    fn down_reveals_a_question_scrolled_away_before_changing_its_answer() {
        let scratch = Directory::new("chooser-hidden-question-key");
        let mut window = scrolling_question_window(&scratch);
        window.press_key(Key::Tab);
        let chrome = window.app().app.answering().unwrap().chrome();
        let (x, y) = middle(chrome.bar.track);
        window.move_to(x, y).wheel(20, false);
        let answer = window.app().app.answering().unwrap();
        assert_eq!(answer.strip.focused, Some(0));
        assert!(answer.chrome().choices[0].control.is_empty());
        let before = answer.question.choices[0].selected.clone();
        window.press_key(Key::Down);
        let answer = window.app().app.answering().unwrap();
        assert!(!answer.chrome().choices[0].control.is_empty());
        assert_ne!(answer.question.choices[0].selected, before);
    }

    #[test]
    fn the_panel_takes_the_whole_window_when_nothing_else_is_asked() {
        let laid = chrome(WINDOW_WIDTH, WINDOW_HEIGHT, &[]);
        assert!(laid.choices.is_empty());
        assert_eq!(laid.panel.bottom(), WINDOW_HEIGHT);
        assert_eq!(laid.header.y, 0);
        assert_eq!(laid.panel.y, laid.header.bottom());
    }

    #[test]
    fn extra_questions_share_the_body_below_the_browser() {
        let asked = questions(3);
        let laid = chrome(WINDOW_WIDTH, WINDOW_HEIGHT, &asked);
        assert_eq!(laid.choices.len(), 3);
        for (choice, area) in asked.iter().zip(&laid.choices) {
            assert_eq!(area.control.intersect(laid.body), area.control, "{area:?}");
            assert!(area.control.bottom() <= WINDOW_HEIGHT, "{area:?}");
            assert!(!area.control.is_empty());
            if choice.is_yes_or_no() {
                assert!(area.label.is_empty(), "a check box carries its own words");
            } else {
                assert!(!area.label.is_empty(), "a list is said what it chooses");
                assert!(area.label.right() <= area.control.x, "{area:?}");
            }
        }
        assert!(laid.choices[0].control.right() <= laid.choices[1].control.x);
    }

    #[test]
    fn many_questions_wrap_instead_of_shrinking_to_nothing() {
        let laid = chrome(WINDOW_WIDTH, WINDOW_HEIGHT, &questions(12));
        assert_eq!(laid.choices.len(), 12);
        let rows = laid
            .choices
            .iter()
            .map(|area| area.control.y)
            .collect::<std::collections::BTreeSet<_>>();
        assert!(rows.len() > 1, "twelve questions fitted on one row");
        for area in &laid.choices {
            assert!(area.control.width >= 40, "{area:?}");
        }
    }

    #[test]
    fn only_open_questions_enable_multiple_file_or_folder_answers() {
        for asking in [
            Asking::OpenFile,
            Asking::OpenFolder,
            Asking::SaveFile,
            Asking::SaveFiles,
        ] {
            let mut request = question(asking);
            request.multiple = true;
            let panel = panel_for(
                &request,
                Text::new().unwrap(),
                None,
                &crate::Kept::default(),
            );
            assert_eq!(
                panel.answers_several(),
                matches!(asking, Asking::OpenFile | Asking::OpenFolder)
            );
        }
    }

    #[test]
    fn a_folder_question_lists_folders_and_answers_the_one_it_is_in() {
        let text = Text::new().expect("the font");
        let mut panel = fixture_panel_for(&question(Asking::OpenFolder), text, None, None);
        assert_eq!(panel.purpose(), Purpose::Folder);
        assert!(panel.fills_the_window());
        assert!(panel.filters()[0].offers_folders_only());
        assert!(!panel.answers_several());
        panel.lay_out(Rect::new(0, 0, WINDOW_WIDTH, WINDOW_HEIGHT));
    }

    /// Chooser embeds the full File Explorer (toolbar, menu, thumbnails, file ops, USB eject)
    /// rather than a stripped-down browser.
    #[test]
    fn another_programs_question_gets_the_whole_of_file_explorer() {
        for asking in [
            Asking::OpenFile,
            Asking::OpenFolder,
            Asking::SaveFile,
            Asking::SaveFiles,
        ] {
            let text = Text::new().expect("the font");
            let mut panel = fixture_panel_for(&question(asking), text, None, None);
            panel.lay_out(Rect::new(0, 0, WINDOW_WIDTH, WINDOW_HEIGHT));
            let browser = seeddesk_app_file_browser::layout::compute(&panel.browser);
            assert!(
                !browser.sidebar.volumes_heading.is_empty(),
                "{asking:?} lists the Devices"
            );
            assert!(
                !browser.toolbar.commands.is_empty(),
                "{asking:?} has File Explorer's toolbar"
            );
        }
    }

    #[test]
    fn an_apps_own_places_are_offered_beside_the_filesystem() {
        let text = Text::new().expect("the font");
        let mut asked = question(Asking::OpenFile);
        asked.places = vec![crate::portal_chooser::Place {
            label: "Notepad files".to_owned(),
            when_empty: "No saved Notepad files yet.".to_owned(),
            items: vec![crate::portal_chooser::Item {
                id: "a1".to_owned(),
                label: "Shopping".to_owned(),
                detail: "Notepad file".to_owned(),
            }],
        }];
        let mut panel = fixture_panel_for(&asked, text, None, None);
        assert_eq!(panel.places().len(), 1);
        assert_eq!(panel.places()[0].label, "Notepad files");
        assert_eq!(panel.places()[0].items[0].label, "Shopping");
        panel.show_place(0);
        panel.select_item(0);
        assert_eq!(
            panel.confirm(),
            Outcome::Chose(Chosen::Item {
                place: 0,
                id: "a1".to_owned(),
            })
        );
    }

    /// Multi-row selection stays enabled in the browser for copy and Trash regardless of request;
    /// only `multiple: true` submits multiple files as the answer.
    #[test]
    fn only_a_request_for_several_files_answers_with_several() {
        let text = Text::new().expect("the font");
        let mut asked = question(Asking::OpenFile);
        asked.multiple = true;
        let panel = fixture_panel_for(&asked, text, None, None);
        assert!(panel.answers_several());

        for asking in [Asking::OpenFile, Asking::SaveFile, Asking::SaveFiles] {
            let text = Text::new().expect("the font");
            let mut one = question(asking);
            one.multiple = asking == Asking::SaveFiles;
            let panel = fixture_panel_for(&one, text, None, None);
            assert!(!panel.answers_several(), "{asking:?} answers one");
        }
    }

    #[test]
    fn the_asking_programs_filters_are_offered_in_the_order_it_gave_them() {
        let text = Text::new().expect("the font");
        let mut asked = question(Asking::OpenFile);
        asked.filters = vec![
            Filter {
                label: "Text documents".to_owned(),
                rules: vec![(0, "*.txt".to_owned())],
            },
            Filter {
                label: "PNG images".to_owned(),
                rules: vec![(1, "image/png".to_owned())],
            },
        ];
        asked.active_filter = 1;
        let panel = fixture_panel_for(&asked, text, None, None);
        assert_eq!(panel.filters().len(), 2);
        assert_eq!(panel.filters()[0].label, "Text documents");
        assert_eq!(panel.active_filter(), 1);
    }

    #[test]
    fn a_save_starts_on_the_name_the_asking_program_suggested() {
        let text = Text::new().expect("the font");
        let mut asked = question(Asking::SaveFile);
        asked.title = "Save as".to_owned();
        asked.accept = "Store".to_owned();
        asked.name = "report".to_owned();
        asked.filters = vec![Filter {
            label: "Text documents".to_owned(),
            rules: vec![(0, "*.txt".to_owned())],
        }];
        let panel = fixture_panel_for(&asked, text, None, None);
        assert_eq!(panel.purpose(), Purpose::Save);
        assert_eq!(panel.name.text(), "report.txt");
        assert_eq!(panel.heading(), "Save as");
        assert_eq!(panel.verb(), "Store");
    }

    #[test]
    fn tab_walks_the_extra_questions_and_the_arrows_answer_them() {
        let mut choices = vec![encoding(), read_only()];
        let laid = chrome(WINDOW_WIDTH, WINDOW_HEIGHT, &choices);
        let mut strip = Strip::new(choices.len());
        assert!(!strip.key(&mut choices, &laid, Key::Right, None));
        assert!(!strip.has_keys());
        assert!(
            !strip.key(&mut choices, &laid, Key::Tab, None),
            "Tab is the whole window's"
        );
        assert!(!strip.step_by_tab(false));
        strip.enter_by_tab(false);
        assert_eq!(strip.focused, Some(0));
        assert!(strip.key(&mut choices, &laid, Key::Right, None));
        assert_eq!(choices[0].selected, "latin1");
        assert!(strip.key(&mut choices, &laid, Key::Left, None));
        assert_eq!(choices[0].selected, "utf8");
        assert!(strip.step_by_tab(false));
        assert_eq!(strip.focused, Some(1));
        assert!(strip.key(&mut choices, &laid, Key::Character, Some(" ")));
        assert_eq!(choices[1].selected, "true", "Space ticks the box");
        assert!(strip.key(&mut choices, &laid, Key::Down, None));
        assert_eq!(choices[1].selected, "false", "and an arrow turns it over");
        assert!(!strip.step_by_tab(false), "the last question is left");
        assert_eq!(strip.focused, None);
        strip.enter_by_tab(true);
        assert_eq!(strip.focused, Some(1));
        assert!(strip.step_by_tab(true));
        assert_eq!(strip.focused, Some(0));
        assert!(!strip.step_by_tab(true), "and so is the first, backwards");
        strip.focused = Some(0);
        assert!(!strip.key(&mut choices, &laid, Key::Enter, None));
        assert!(!strip.key(&mut choices, &laid, Key::Escape, None));

        let mut none: Vec<Choice> = Vec::new();
        let nothing = chrome(WINDOW_WIDTH, WINDOW_HEIGHT, &none);
        assert!(!Strip::new(0).key(&mut none, &nothing, Key::Tab, None));
    }

    #[test]
    fn browser_modals_keep_typing_and_navigation_with_a_portal_choice_focused() {
        use seeddesk_app_file_browser::shell::{test::TestWindow, Application as _};
        use std::os::unix::ffi::OsStrExt;

        let scratch = seeddesk_app_file_browser::test_support::Directory::new("portal-modal-keys");
        scratch.write("one.txt", "kept");
        let mut asked = question(Asking::OpenFile);
        asked.folder = scratch.path.as_os_str().as_bytes().to_vec();
        asked.choices = vec![encoding(), read_only()];
        let chooser = fixture_panel_for(&asked, Text::new().expect("the font"), None, None);
        let mut answering =
            Answering::new(asked, format!("file-chooser:{}", "0".repeat(32)), chooser);
        let (width, height) = answering.opening_size();
        let mut window = TestWindow::open(
            seeddesk_app_ui::this_application!(),
            shell::Window::new("Open a file", width, height),
            |desk, window| {
                Explorer::start(desk, window, Browser::Answering(Box::new(answering)))
                    .expect("the question's window")
            },
        );
        window.press_key(Key::Down);
        window.press_key(Key::Tab);
        let focused = window.app().app.answering().unwrap().strip.focused;
        assert!(focused.is_some());
        window.press_key(Key::F2);
        assert!(window.app().app.dialog.is_some());
        let id = window.window();
        assert!(window.app_mut().fields(id).is_some());
        window.type_text("a name");
        window.press_key(Key::Left);
        let dialog = window.app().app.dialog.as_ref().unwrap();
        assert_eq!(dialog.field.as_ref().unwrap().text(), "a name.txt");
        let answering = window.app().app.answering().unwrap();
        assert_eq!(answering.question.choices[0].selected, "utf8");
        assert_eq!(answering.question.choices[1].selected, "false");
        assert_eq!(answering.strip.focused, focused);
        assert!(!answering.questions_have_keys());
        window.press_key(Key::Escape);
        assert!(window.app().app.dialog.is_none());
        assert!(window.app().app.answering().unwrap().questions_have_keys());

        // The same gate yields navigation to a context menu, without losing
        // the choice that resumes after dismissal.
        let area = window
            .app()
            .app
            .answering()
            .unwrap()
            .chooser
            .layout()
            .browser;
        window.move_to(f64::from(area.centre_x()), f64::from(area.centre_y()));
        window.press(BTN_RIGHT).release(BTN_RIGHT);
        assert!(window.app().app.context_menu.is_some());
        window.press_key(Key::Down);
        let answering = window.app().app.answering().unwrap();
        assert_eq!(answering.question.choices[0].selected, "utf8");
        assert_eq!(answering.question.choices[1].selected, "false");
        assert_eq!(answering.strip.focused, focused);
    }

    #[test]
    fn the_network_editor_keeps_tab_and_typing_with_portal_choices_present() {
        use seeddesk_app_file_browser::field_input::Host as _;
        use seeddesk_app_file_browser::shell::{test::TestWindow, Application as _};
        use std::os::unix::ffi::OsStrExt;

        let scratch =
            seeddesk_app_file_browser::test_support::Directory::new("portal-network-keys");
        // A strip that held the keys before the panel opened must also yield
        // the fields, rather than swallowing their typing and editing keys.
        for strip_focus in [None, Some(0)] {
            let mut asked = question(Asking::OpenFile);
            asked.folder = scratch.path.as_os_str().as_bytes().to_vec();
            asked.choices = vec![encoding(), read_only()];
            let chooser = fixture_panel_for(&asked, Text::new().expect("the font"), None, None);
            let mut answering =
                Answering::new(asked, format!("file-chooser:{}", "0".repeat(32)), chooser);
            answering.strip.focused = strip_focus;
            let (width, height) = answering.opening_size();
            let mut window = TestWindow::open(
                seeddesk_app_ui::this_application!(),
                shell::Window::new("Open a file", width, height),
                |desk, window| {
                    Explorer::start(desk, window, Browser::Answering(Box::new(answering)))
                        .expect("the question's window")
                },
            );
            window.app_mut().app.network.edit(false);
            let id = window.window();
            for (index, words) in ["work-server", "/srv/projects", "Work projects"]
                .into_iter()
                .enumerate()
            {
                assert_eq!(
                    window.app().app.network.field_focused(10 + index),
                    Some(true)
                );
                assert!(window.app_mut().fields(id).is_some());
                window.type_text(words);
                assert_eq!(window.app().app.text_field().unwrap().field.text(), words);
                window.press_key(Key::Tab);
            }
            for words in ["work-server", "/srv/projects", "Work projects"] {
                assert_eq!(window.app().app.text_field().unwrap().field.text(), words);
                window.press_key(Key::Tab);
            }
            let answering = window.app().app.answering().unwrap();
            assert_eq!(answering.question.choices[0].selected, "utf8");
            assert_eq!(answering.question.choices[1].selected, "false");
            assert_eq!(answering.strip.focused, strip_focus);

            window.press_key(Key::Escape);
            assert!(!window.app().app.network.panel_open());
            window.press_key(Key::Tab);
            assert_eq!(
                window.app().app.answering().unwrap().strip.focused,
                Some(if strip_focus.is_some() { 1 } else { 0 })
            );
            assert!(window.app().app.answering().unwrap().questions_have_keys());
        }
    }

    /// Verifies option lists use the shared `Combobox` and Escape closes the open list without
    /// dismissing the chooser.
    #[test]
    fn a_list_of_options_is_answered_from_its_open_list() {
        let mut choices = vec![encoding(), read_only()];
        let laid = chrome(WINDOW_WIDTH, WINDOW_HEIGHT, &choices);
        let mut strip = Strip::new(choices.len());
        strip.focused = Some(0);
        assert!(strip.key(&mut choices, &laid, Key::Character, Some(" ")));
        let (open, list) = strip.open_list(&laid, &choices).expect("an open list");
        assert_eq!(open, 0);
        assert_eq!(list.count(), 3);
        assert_eq!(
            strip.lists[0].highlighted(),
            0,
            "it opens on what is chosen"
        );
        assert!(
            Rect::from(list.frame).bottom() <= laid.choices[0].control.y,
            "at the window's foot the list opens upward, over the panel"
        );

        assert!(strip.key(&mut choices, &laid, Key::Down, None));
        assert!(strip.key(&mut choices, &laid, Key::Down, None));
        assert_eq!(
            choices[0].selected, "utf8",
            "moving the highlight chooses nothing"
        );
        assert!(strip.key(&mut choices, &laid, Key::Enter, None));
        assert_eq!(choices[0].selected, "sjis");
        assert!(
            strip.open_list(&laid, &choices).is_none(),
            "choosing puts it away"
        );

        assert!(strip.key(&mut choices, &laid, Key::Character, Some(" ")));
        assert_eq!(
            strip.lists[0].highlighted(),
            2,
            "it opens on the new answer"
        );
        assert!(strip.key(&mut choices, &laid, Key::Up, None));
        assert!(strip.key(&mut choices, &laid, Key::Escape, None));
        assert_eq!(choices[0].selected, "sjis", "Escape chooses nothing");
        assert!(strip.open_list(&laid, &choices).is_none());
        assert_eq!(
            strip.focused,
            Some(0),
            "and leaves the keyboard where it was"
        );

        assert!(strip.key(&mut choices, &laid, Key::Character, Some(" ")));
        assert!(strip.step_by_tab(false));
        assert!(strip.open_list(&laid, &choices).is_none());
        assert_eq!(strip.focused, Some(1));
    }

    #[test]
    fn the_pointer_opens_a_list_chooses_from_it_and_ticks_a_box() {
        let mut choices = vec![encoding(), read_only()];
        let laid = chrome(WINDOW_WIDTH, WINDOW_HEIGHT, &choices);
        let mut strip = Strip::new(choices.len());
        let (field_x, field_y) = middle(laid.choices[0].control);
        assert!(strip.press(&laid, &choices, field_x, field_y));
        assert!(strip.release(&laid, &mut choices, field_x, field_y));
        let (_, list) = strip.open_list(&laid, &choices).expect("a press opens it");
        assert_eq!(strip.focused, Some(0));

        let second = combobox::option(&list, 1).expect("a second row");
        let (x, y) = middle(second);
        assert!(
            strip.pointed(&laid, &choices, x, y),
            "the pointer highlights"
        );
        assert_eq!(strip.lists[0].highlighted(), 1);
        assert!(strip.press(&laid, &choices, x, y));
        assert!(strip.release(&laid, &mut choices, x, y));
        assert_eq!(choices[0].selected, "latin1");
        assert!(strip.open_list(&laid, &choices).is_none());

        assert!(strip.press(&laid, &choices, field_x, field_y));
        let (header_x, header_y) = middle(laid.header);
        assert!(strip.release(&laid, &mut choices, header_x, header_y));
        assert!(strip.open_list(&laid, &choices).is_none());

        // A press away from an open list only puts the list away: the panel
        // behind it is never pressed through it.
        assert!(strip.press(&laid, &choices, field_x, field_y));
        assert!(strip.release(&laid, &mut choices, field_x, field_y));
        let (panel_x, panel_y) = middle(laid.panel);
        let list = strip.open_list(&laid, &choices).expect("open again").1;
        assert!(!list.frame.holds(panel_x, panel_y));
        assert!(strip.press(&laid, &choices, panel_x, panel_y));
        assert!(strip.open_list(&laid, &choices).is_none());
        assert!(strip.release(&laid, &mut choices, panel_x, panel_y));
        assert_eq!(choices[0].selected, "latin1");
        assert!(!strip.press(&laid, &choices, panel_x, panel_y));
        assert_eq!(strip.focused, None);

        let (box_x, box_y) = middle(laid.choices[1].control);
        assert!(strip.press(&laid, &choices, box_x, box_y));
        assert!(strip.release(&laid, &mut choices, box_x, box_y));
        assert!(choices[1].is_yes(), "a press ticks the box");
        assert_eq!(strip.focused, Some(1));
    }

    #[test]
    fn a_wheel_over_a_long_open_list_scrolls_it() {
        let mut long = encoding();
        long.options = (0..20)
            .map(|index| (format!("o{index}"), format!("Option {index}")))
            .collect();
        long.selected = "o0".to_owned();
        let choices = vec![long];
        let laid = chrome(WINDOW_WIDTH, WINDOW_HEIGHT, &choices);
        let mut strip = Strip::new(1);
        strip.open(0, &laid, &choices);
        let (_, list) = strip.open_list(&laid, &choices).expect("an open list");
        assert!(list.scrolls());
        let inside = (list.frame.x + 4, list.frame.y + 4);
        assert!(strip.wheel(
            &laid,
            &choices,
            Some(inside),
            seeddesk_app_file_browser::scroll_view::Wheel::notches(1)
        ));
        let (_, scrolled) = strip.open_list(&laid, &choices).expect("still open");
        assert_eq!(scrolled.first, list.first + 3);
        let (header_x, header_y) = middle(laid.header);
        assert!(
            !strip.wheel(
                &laid,
                &choices,
                Some((header_x as i32, header_y as i32)),
                seeddesk_app_file_browser::scroll_view::Wheel::notches(1)
            ),
            "a wheel elsewhere is the panel's"
        );
    }

    #[test]
    fn the_strip_wears_the_shared_controls_and_is_out_of_reach_behind_the_question() {
        let choices = vec![encoding(), read_only()];
        let laid = chrome(WINDOW_WIDTH, WINDOW_HEIGHT, &choices);
        let mut strip = Strip::new(choices.len());
        strip.focused = Some(1);
        strip.open(0, &laid, &choices);
        let field = laid.choices[0].control;
        let check = laid.choices[1].control;
        let pixel = painted(&choices, &laid, &strip, true);
        assert_eq!(
            pixel(check.x, check.centre_y()),
            theme::field_edge_focused(),
            "the box the keyboard is on wears the focus colour round it"
        );
        let (_, list) = strip.open_list(&laid, &choices).expect("an open list");
        let frame = Rect::from(list.frame);
        assert_eq!(pixel(frame.centre_x(), frame.y), theme::role_dialog_edge());
        let first = combobox::option(&list, 0).expect("a row");
        assert_eq!(
            pixel(first.x + 2, first.centre_y()),
            theme::row_selected(),
            "the list opens with the chosen option highlighted"
        );

        let pixel = painted(&choices, &laid, &strip, false);
        assert_eq!(
            pixel(field.x + 3, field.centre_y()),
            theme::role_button_disabled()
        );
        assert_ne!(
            pixel(check.x, check.centre_y()),
            theme::field_edge_focused()
        );
        assert_eq!(
            pixel(frame.centre_x(), frame.y),
            theme::role_dialog(),
            "and no list stands open over the question"
        );
    }

    #[test]
    fn point_at_reports_the_shared_controls_and_what_they_say() {
        use seeddesk_app_ui::inventory::Value;
        let text = Text::new().expect("the font");
        let mut asked = question(Asking::OpenFile);
        asked.choices = vec![encoding(), read_only()];
        let laid = chrome(WINDOW_WIDTH, WINDOW_HEIGHT, &asked.choices);
        let mut panel = fixture_panel_for(&asked, text, None, None);
        panel.lay_out(laid.panel);
        let mut strip = Strip::new(asked.choices.len());
        let field = laid.choices[0].control;
        let check = laid.choices[1].control;

        let scene = Scene {
            chooser: &panel,
            question: &asked,
            strip: &strip,
            chrome: chrome(WINDOW_WIDTH, WINDOW_HEIGHT, &asked.choices),
        };
        let found = inventory(&scene, 4096);
        let node = |role: &str, area: Rect| {
            found
                .nodes
                .iter()
                .find(|node| {
                    node.role == role && node.is_rect(area.x, area.y, area.width, area.height)
                })
                .unwrap_or_else(|| panic!("no {role} at {area:?}"))
        };
        let combobox_node = node("combobox", field);
        assert_eq!(combobox_node.label, "Encoding: Unicode");
        assert_eq!(combobox_node.value, Some(Value::text("Unicode", None)));
        assert_eq!(combobox_node.interaction.expanded, Some(false));
        assert!(combobox_node.interaction.enabled);
        let check_node = node("checkbox", check);
        assert_eq!(check_node.label, "Read only");
        assert_eq!(check_node.interaction.checked, Some(false));
        node("text", laid.choices[0].label);

        strip.open(0, &laid, &asked.choices);
        let scene = Scene {
            chooser: &panel,
            question: &asked,
            strip: &strip,
            chrome: chrome(WINDOW_WIDTH, WINDOW_HEIGHT, &asked.choices),
        };
        let (_, list) = strip
            .open_list(&laid, &asked.choices)
            .expect("an open list");
        let second = combobox::option(&list, 1).expect("a second row");
        let (x, y) = middle(second);
        let answer = payload(&scene, x, y).expect("an answer over the list");
        let last = answer.nodes.last().expect("a node");
        assert_eq!((last.role, last.label.as_str()), ("menu-item", "Latin-1"));
        let found = inventory(&scene, 4096);
        let items = found
            .nodes
            .iter()
            .filter(|node| node.role == "menu-item")
            .map(|node| (node.label.as_str(), node.interaction.selected))
            .collect::<Vec<_>>();
        assert!(items.contains(&("Unicode", Some(true))), "{items:?}");
        assert!(items.contains(&("Latin-1", Some(false))), "{items:?}");

        strip.close();
        panel.ask_to_replace(PathBuf::from("/tmp"), vec![PathBuf::from("/tmp/one.txt")]);
        let scene = Scene {
            chooser: &panel,
            question: &asked,
            strip: &strip,
            chrome: chrome(WINDOW_WIDTH, WINDOW_HEIGHT, &asked.choices),
        };
        let found = inventory(&scene, 4096);
        let combobox_node = found
            .nodes
            .iter()
            .find(|node| node.role == "combobox")
            .expect("the list is still there");
        assert!(!combobox_node.interaction.enabled);
    }

    #[test]
    fn folder_share_question_blocks_extra_choices_exposes_two_buttons_and_replaces_nothing() {
        use seeddesk_app_file_browser::shell::test::TestWindow;
        let scratch = Directory::new("chooser-folder-share-window");
        let mut asked = question(Asking::OpenFolder);
        asked.title = "Choose a folder".into();
        asked.accept = "Choose".into();
        asked.confirm_broad_folder = true;
        asked.folder = scratch.path.as_os_str().as_bytes().to_vec();
        asked.choices = vec![encoding(), read_only()];

        let requests = ManualTerminals::default();
        let chooser = fixture_panel_for(&asked, Text::new().unwrap(), None, None);
        let mut answering = Answering::new(asked, "file-chooser:abcd".into(), chooser);
        answering.executor = TerminalExecutor::Manual(requests.clone());
        answering.resized(WINDOW_WIDTH, WINDOW_HEIGHT);
        let mut window = TestWindow::open(
            seeddesk_app_ui::this_application!(),
            shell::Window::new("Choose a folder", WINDOW_WIDTH, WINDOW_HEIGHT),
            |desk, window| {
                Explorer::start(desk, window, Browser::Answering(Box::new(answering))).unwrap()
            },
        );

        window.press_key(Key::Enter);
        assert!(requests.borrow().is_empty());
        {
            let answer = window.app().app.answering().unwrap();
            assert!(answer.question_stands());
            assert!(answer.chooser.replacing().is_none());
            let found = answer.inventory(4096);
            let combobox_node = found
                .nodes
                .iter()
                .find(|node| node.role == "combobox")
                .expect("the extra choice remains visible");
            assert!(!combobox_node.interaction.enabled);
            let checkbox_node = found
                .nodes
                .iter()
                .find(|node| node.role == "checkbox")
                .expect("the checkbox remains visible");
            assert!(!checkbox_node.interaction.enabled);
            let buttons: Vec<&str> = found
                .nodes
                .iter()
                .filter(|node| node.role == "button")
                .map(|node| node.label.as_str())
                .collect();
            assert_eq!(buttons, vec!["Choose another folder", "Share folder"]);
        }

        let checkbox = window.app().app.answering().unwrap().chrome().choices[1].control;
        window.click(
            f64::from(checkbox.centre_x()),
            f64::from(checkbox.centre_y()),
        );
        assert!(!window.app().app.answering().unwrap().question.choices[1].is_yes());
        assert!(window.app().app.answering().unwrap().question_stands());

        window.press_key(Key::Tab);
        window.press_key(Key::Enter);
        let (request, _reply) = requests.borrow_mut().remove(0);
        let request = request.prepare();
        let Terminal::Choose {
            paths, replacing, ..
        } = request.get()
        else {
            panic!("expected folder submission");
        };
        assert_eq!(paths, &vec![scratch.path.as_os_str().as_bytes().to_vec()]);
        assert!(replacing.is_empty());
    }

    #[test]
    fn folder_share_question_defers_to_desktop_card_unless_already_kept() {
        use seeddesk_app_file_browser::shell::test::TestWindow;
        let scratch = Directory::new("chooser-folder-share-defer");
        let checkout = scratch.path.join("projects/SeedDesk");
        std::fs::create_dir_all(&checkout).unwrap();

        // When the chosen folder holds a SeedDesk place and is not kept, the
        // in-window broad-folder question is skipped so only the desktop card asks.
        let mut asked = question(Asking::OpenFolder);
        asked.title = "Choose a folder".into();
        asked.accept = "Choose".into();
        asked.confirm_broad_folder = true;
        asked.folder = scratch.path.as_os_str().as_bytes().to_vec();
        asked.seeddesk_places = vec![checkout.as_os_str().as_bytes().to_vec()];
        let requests = ManualTerminals::default();
        let chooser = fixture_panel_for(&asked, Text::new().unwrap(), None, None);
        let mut answering = Answering::new(asked.clone(), "file-chooser:defer1".into(), chooser);
        answering.executor = TerminalExecutor::Manual(requests.clone());
        answering.resized(WINDOW_WIDTH, WINDOW_HEIGHT);
        let mut window = TestWindow::open(
            seeddesk_app_ui::this_application!(),
            shell::Window::new("Choose a folder", WINDOW_WIDTH, WINDOW_HEIGHT),
            |desk, window| {
                Explorer::start(desk, window, Browser::Answering(Box::new(answering))).unwrap()
            },
        );
        window.press_key(Key::Enter);
        assert!(
            !window.app().app.answering().unwrap().question_stands(),
            "desktop's protected card asks instead of the in-window broad-folder question"
        );
        assert_eq!(requests.borrow().len(), 1);

        // When the chosen folder IS kept for this app, the desktop card will
        // not follow, so the in-window broad-folder question still asks.
        let mut kept_asked = asked;
        kept_asked.kept_places = vec![scratch.path.as_os_str().as_bytes().to_vec()];
        let requests_kept = ManualTerminals::default();
        let chooser_kept = fixture_panel_for(&kept_asked, Text::new().unwrap(), None, None);
        let mut answering_kept =
            Answering::new(kept_asked, "file-chooser:defer2".into(), chooser_kept);
        answering_kept.executor = TerminalExecutor::Manual(requests_kept.clone());
        answering_kept.resized(WINDOW_WIDTH, WINDOW_HEIGHT);
        let mut window_kept = TestWindow::open(
            seeddesk_app_ui::this_application!(),
            shell::Window::new("Choose a folder", WINDOW_WIDTH, WINDOW_HEIGHT),
            |desk, window| {
                Explorer::start(desk, window, Browser::Answering(Box::new(answering_kept))).unwrap()
            },
        );
        window_kept.press_key(Key::Enter);
        assert!(
            window_kept.app().app.answering().unwrap().question_stands(),
            "a kept place still asks the in-window broad-folder question"
        );
        assert!(requests_kept.borrow().is_empty());
    }

    #[test]
    fn an_extra_question_reads_out_as_its_label_and_its_answer() {
        assert_eq!(choice_label(&encoding()), "Encoding: Unicode");
    }

    #[test]
    fn a_set_save_configures_the_shared_worker_check() {
        let mut set = question(Asking::SaveFiles);
        set.save_files = vec![b"one.txt".to_vec(), b"two.txt".to_vec()];
        let panel = fixture_panel_for(&set, Text::new().expect("font"), None, None);
        assert_eq!(panel.purpose(), Purpose::Folder);
        // The shared chooser's deterministic tests cover request, reply and
        // approval; this window passes the desktop's exact supplied names.
        assert_eq!(
            panel.replacement_names_for_folder(),
            Some(
                [
                    std::ffi::OsString::from("one.txt"),
                    std::ffi::OsString::from("two.txt")
                ]
                .as_slice()
            )
        );
    }

    #[test]
    fn a_path_that_could_not_cross_the_boundary_is_not_offered_as_one() {
        assert_eq!(
            path_bytes(Path::new("/tmp/one.txt")),
            Some(b"/tmp/one.txt".to_vec())
        );
        assert_eq!(path_bytes(Path::new("")), None);
    }

    /// Verifies full parity between the chooser's embedded browser and standalone File Explorer
    /// (commands, pixels, menus, clipboard) so browser drift fails here. Worker results are
    /// withheld from both windows so async sizes and thumbnails cannot race and skew pixel
    /// comparison.
    #[test]
    fn a_question_shows_exactly_the_browser_file_explorer_shows() {
        use seeddesk_app_file_browser::commands::Shortcut;
        use seeddesk_app_file_browser::shell::test::TestWindow;
        use seeddesk_app_file_browser::shell::Application as _;
        use std::os::unix::ffi::OsStrExt;

        let describe = |table: seeddesk_app_file_browser::commands::Table<u32>| {
            table
                .commands
                .into_iter()
                .map(|command| {
                    (
                        command.action,
                        command.name,
                        command.shortcuts,
                        command.enabled,
                        command.checked,
                    )
                })
                .collect::<Vec<_>>()
        };
        let scratch =
            seeddesk_app_file_browser::test_support::Directory::new("file-explorer-parity");
        for name in ["alpha.txt", "beta.txt", "gamma.txt"] {
            seeddesk_atomic_file::write(scratch.path.join(name), "x").expect("a file");
        }
        std::fs::create_dir(scratch.path.join("folder")).expect("a folder");
        let home = seeddesk_app_file_browser::places::home();

        for (asking, purpose) in [
            (Asking::OpenFile, Purpose::Open),
            (Asking::SaveFile, Purpose::Save),
        ] {
            let mut own = TestWindow::open(
                seeddesk_app_ui::this_application!(),
                shell::Window::new(crate::TITLE, theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT),
                |desk, window| {
                    let mut app = crate::browser(
                        Text::new().expect("the font"),
                        home.clone(),
                        scratch.path.clone(),
                        &crate::Kept::default(),
                    );
                    crate::finish_fixture_listing(&mut app);
                    let standalone = describe(app.command_table());
                    let app = Chooser::in_window(app, purpose).browser;
                    assert_eq!(
                        describe(app.command_table()),
                        standalone,
                        "{asking:?}: question mode offers the standalone commands"
                    );
                    Explorer::start(desk, window, Browser::Own(Box::new(app)))
                        .expect("File Explorer's window opens on a scratch directory")
                },
            );

            let mut asked = question(asking);
            asked.title = purpose.title().to_owned();
            asked.accept = purpose.verb().to_owned();
            asked.folder = scratch.path.as_os_str().as_bytes().to_vec();
            asked.name = "report.txt".to_owned();
            let chooser = fixture_panel_for(&asked, Text::new().expect("the font"), None, None);
            let mut answering =
                Answering::new(asked, format!("file-chooser:{}", "0".repeat(32)), chooser);
            let (width, height) = answering.opening_size();
            let mut question_window = TestWindow::open(
                seeddesk_app_ui::this_application!(),
                shell::Window::new(purpose.title(), width, height),
                |desk, window| {
                    answering.resized(width, height);
                    Explorer::start(desk, window, Browser::Answering(Box::new(answering)))
                        .expect("the question's window opens on a scratch directory")
                },
            );

            let browser = question_window.app().app.area();
            assert_eq!(
                (browser.width, browser.height),
                (theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT),
                "{asking:?}: the question's browser opens as large as File Explorer's own"
            );

            let ours = describe(own.app().commands(own.window()));
            let theirs = describe(question_window.app().commands(question_window.window()));
            let mut expected = ours;
            expected.extend([
                (
                    QUESTION_COMMANDS,
                    purpose.verb().to_owned(),
                    vec![Shortcut::named(Key::Enter).any_modifiers()],
                    true,
                    false,
                ),
                (
                    QUESTION_COMMANDS + 1,
                    seeddesk_app_file_browser::localization::text("Cancel").to_owned(),
                    vec![Shortcut::named(Key::Escape).any_modifiers()],
                    true,
                    false,
                ),
                (
                    QUESTION_COMMANDS + 200,
                    files::Filter::everything().label,
                    Vec::new(),
                    true,
                    true,
                ),
            ]);
            assert_eq!(
                theirs, expected,
                "{asking:?}: every shared command and exact question command"
            );

            let same_browser = |own: &TestWindow<Explorer>, question: &TestWindow<Explorer>| {
                let mine = own.frame();
                let theirs = question.frame();
                let mut differing = 0_usize;
                for y in 0..browser.height {
                    for x in 0..browser.width {
                        if mine.at(x, y) != theirs.at(browser.x + x, browser.y + y) {
                            differing += 1;
                        }
                    }
                }
                differing
            };
            assert_eq!(
                same_browser(&own, &question_window),
                0,
                "{asking:?}: pixels of the browser differ between the two windows"
            );

            let row = seeddesk_app_file_browser::layout::compute(&own.app().app)
                .list
                .rows
                .iter()
                .find(|(_, index)| {
                    own.app()
                        .app
                        .row(*index)
                        .is_some_and(|entry| entry.name == "beta.txt")
                })
                .map(|(row, _)| *row)
                .expect("a row for beta.txt");
            let (x, y) = middle(row);
            own.move_to(x, y).press(BTN_RIGHT).release(BTN_RIGHT);
            question_window
                .move_to(x + f64::from(browser.x), y + f64::from(browser.y))
                .press(BTN_RIGHT)
                .release(BTN_RIGHT);
            assert!(own.app().app.context_menu.is_some(), "{asking:?}");
            assert!(
                question_window.app().app.context_menu.is_some(),
                "{asking:?}"
            );
            assert_eq!(
                own.app().app.menu(),
                question_window.app().app.menu(),
                "{asking:?}: every shared file-menu row"
            );
            assert_eq!(
                same_browser(&own, &question_window),
                0,
                "{asking:?}: the menu on a file differs between the two windows"
            );

            own.press_key(Key::Escape);
            question_window.press_key(Key::Escape);
            own.click(x, y);
            question_window.click(x + f64::from(browser.x), y + f64::from(browser.y));
            own.chord(shell::test::CTRL, shell::Keysym::c);
            question_window.chord(shell::test::CTRL, shell::Keysym::c);
            let copied = own.copied(seeddesk_app_file_browser::drag::COPIED_FILES);
            assert!(
                copied.is_some(),
                "{asking:?}: File Explorer copies the file"
            );
            assert_eq!(
                question_window.copied(seeddesk_app_file_browser::drag::COPIED_FILES),
                copied,
                "{asking:?}"
            );
        }
    }
    #[test]
    fn real_picker_locale_refresh_keeps_ticket_choices_selection_and_owned_failure() {
        use seeddesk_app_file_browser::regional::{self, Language, Preferences};
        let english = Preferences {
            language: Language::English,
            ..Default::default()
        };
        let german = Preferences {
            language: Language::German,
            ..Default::default()
        };
        let scratch = Directory::new("chooser-live-language");
        seeddesk_atomic_file::write(
            scratch.join("External Save {name} Grüße.txt"),
            b"opaque bytes",
        )
        .unwrap();
        let requests = ManualTerminals::default();
        let mut window = regional::with_preferences(&english, || {
            manual_question_window(&scratch, requests.clone())
        });
        let title = window.app().app.answering().unwrap().question.title.clone();
        window.press_key(Key::Enter);
        let (request, reply) = requests.borrow_mut().remove(0);
        let request = request.prepare();
        let Terminal::Choose {
            ticket,
            paths,
            choices,
            filter,
            replacing,
            receipt_kind,
        } = request.get()
        else {
            panic!("selection request");
        };
        assert_eq!(*receipt_kind, None);
        assert_eq!(ticket, "file-chooser:abcd");
        assert_eq!(*filter, 0);
        assert!(replacing.is_empty());
        let choice_bytes = serde_json::to_vec(choices).unwrap();
        reply
            .send(Err(portal_chooser::Failure::refused_message(
                "SeedDesk did not answer in time; confirm again.",
            )))
            .unwrap();
        window.turn();
        let before = window.frame();
        regional::with_preferences(&german, || {
            window.regional_changed(true).repaint();
        });
        let answer = window.app().app.answering().unwrap();
        assert_eq!(answer.question.title, title);
        assert_eq!(
            answer
                .chooser
                .answer_paths()
                .iter()
                .map(|p| path_bytes(p).unwrap())
                .collect::<Vec<_>>(),
            *paths
        );
        assert_eq!(
            answer.chooser.browser.notice.text(),
            "SeedDesk hat nicht rechtzeitig geantwortet. Bestätigen Sie erneut."
        );
        assert!(!answer.uncertain);
        assert!(!answer.chooser.confirm_busy());
        assert_ne!(before.pixels, window.frame().pixels);
        assert!(requests.borrow().is_empty());
        assert_eq!(
            serde_json::to_vec(
                &answer
                    .question
                    .choices
                    .iter()
                    .map(|c| (c.id.clone(), c.selected.clone()))
                    .collect::<Vec<_>>()
            )
            .unwrap(),
            choice_bytes
        );
    }
}
