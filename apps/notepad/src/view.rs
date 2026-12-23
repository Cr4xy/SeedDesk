//! Single-source-of-truth window layout: one measurement pass produces `Layout`, shared by
//! painting, pointer hit-testing, and "Point at..." so they cannot disagree.

use seeddesk_app_drawing::widget_source;
use seeddesk_app_services::regional;
use std::ops::Range;

use crate::app::{App, Command, Tab};
use crate::content_colours::{
    came_in, came_in_strong, filler_stripe, link, role_faint_text, went_out, went_out_strong, Inks,
};
use crate::dialog::{ActionAnswer, Modal};
use crate::document::TAB_WIDTH;
use crate::font::Fonts;
use crate::inspect::WidgetSource;
use crate::wrap::Row;
use seeddesk_app_documents::document::{Question, Unsaved};
use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::geom::Rect;
use seeddesk_app_drawing::text::Align;
use seeddesk_app_widgets::controls::{self, Look};
use seeddesk_app_widgets::dialog;
use seeddesk_app_widgets::find_bar;
use seeddesk_app_widgets::menu;
use seeddesk_app_widgets::scroll_view::{Extent, ScrollView};
use seeddesk_app_widgets::split_pane::{Sizes, Split, SplitStyle};
use seeddesk_app_widgets::status_line::{self, Line, StatusLine, Words};
use seeddesk_app_widgets::tabs::{self, Part, Placement, TabStrip, TabStyle};
use seeddesk_app_widgets::{theme, tooltip};
use seeddesk_ui::ButtonState;

// The colours only Notepad paints. Everything else — the window, the panels,
// the words, the buttons, the fields — is the shared appearance in
// `seeddesk_app_widgets::theme`, which every app's window is drawn in.

/// The strips the tabs, the line numbers and the status line stand on, a step
/// darker than the window, so the document and its toolbar stand out of them.
#[cfg(test)]
const BAR: u32 = seeddesk_app_widgets::tabs::DOCUMENT_GROUND;
#[cfg(test)]
pub const EDITOR_BACKGROUND: u32 = theme::FIELD;
/// The wash behind a place the search found, which is every match except the
/// one being shown — that one is selected, and draws as a selection does.
#[cfg(test)]
const FIND_MATCH: u32 = find_bar::MATCH;
#[cfg(test)]
const WORD_MATCH: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .app_notepad_view_word_match
    .argb();

#[must_use]
fn bar() -> u32 {
    seeddesk_app_widgets::tabs::role_document_ground()
}
#[must_use]
fn find_match() -> u32 {
    find_bar::role_match()
}
/// The space around a rendered page, in logical pixels.
pub const PAGE_MARGIN: i32 = 24;

/// Max line length (16 KiB) for syntax colouring, word-match marks, and inline diff, which scan the
/// whole line per visible row; longer lines (e.g. minified files) render plain with all characters
/// intact.
pub const MARKED_LINE_BYTES: usize = 16 * 1024;

/// The inks one row of text is drawn in: those for what the whole row stands
/// on, and for the changed words on it, by their places in the line.
struct RowInks<'a> {
    row: &'a Inks,
    strong: &'a Inks,
    changed: Vec<Range<usize>>,
}

impl<'a> RowInks<'a> {
    const fn all(row: &'a Inks) -> Self {
        Self {
            row,
            strong: row,
            changed: Vec::new(),
        }
    }

    fn at(&self, byte: usize) -> &'a Inks {
        let index = self.changed.partition_point(|part| part.end <= byte);
        let changed = self.changed.get(index);
        if changed.is_some_and(|part| part.start <= byte) {
            self.strong
        } else {
            self.row
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Control {
    Tab(String),
    CloseTab(String),
    EmptyTabStrip,
    NewTab,
    Command(Command),
    RetryNote,
    RetryProtection,
    RetryFailedSave,
    RetryDisk,
    SaveNewNote,
    DiscardRecoveredCopy,
    ReloadFromDisk,
    KeepMine,
    ShowDifferences,
    /// Take the right side of a comparison and put it away.
    AcceptDisk,
    /// Take the left side of a comparison back and put it away.
    DeclineDisk,
    /// Stop asking about a file that changed again while it was compared.
    KeepComparing,
    /// Compare the file as it is now with the left side.
    CompareWithLeft,
    /// Compare the file as it is now with the right side, which becomes the
    /// left one.
    CompareWithRight,
    /// A part of the search band, the band between its controls included.
    Find(find_bar::Part),
    Editor,
    /// Selectable retained text on the read-only side of a comparison.
    Reference,
    /// The mark beside a captured comparison's line that shows the
    /// unchanged lines it stands for, named by that line of the right side.
    Expander(usize),
    Spelling(crate::spelling_panel::Part),
    VerticalScrollbar,
    HorizontalScrollbar,
    NoticeScrollbar,
    ComparisonDivider,
    ModalField,
    ModalAccept,
    ModalCancel,
    ModalAnswer(Unsaved),
    ActionAnswer(ActionAnswer),
    ModalPanel,
    /// Outside the panel, which is where a click puts the panel away.
    Scrim,
}

/// A scrollbar's track and the thumb standing in it, counted in rows down the
/// page or columns across it.
pub use seeddesk_app_widgets::scrollbar::Scrollbar;

/// The band that offers to reload a file something else changed, and that
/// answers a comparison with it.
#[derive(Clone, Debug)]
pub struct NoticeBand {
    pub rect: Rect,
    /// Every row of the message, wherever it is scrolled to.
    pub message_rect: Rect,
    /// What scrolls: the message while its answers fit below it, and everything in a window too
    /// small for that.
    pub viewport: Rect,
    /// Where the answers show.
    pub answers: Rect,
    pub extent: Extent,
    pub scrollbar: Option<Scrollbar>,
    pub message: String,
    pub buttons: Vec<NoticeButton>,
}

#[derive(Clone, Debug)]
pub struct NoticeButton {
    pub control: Control,
    pub rect: Rect,
    pub label: &'static str,
}

/// The two sides of a comparison, measured. The right side is the ordinary
/// editor — `Layout::gutter` and `Layout::text` — and these are the rest.
#[derive(Clone, Copy, Debug)]
pub struct ComparisonPanes {
    pub header: Rect,
    pub left_label: Rect,
    pub right_label: Rect,
    pub left_gutter: Rect,
    pub left_text: Rect,
    /// The divider between the two sides, which the person moves, laid out
    /// down through the strip and both sides.
    pub split: Split,
}

#[derive(Clone, Debug)]
pub struct ToolButton {
    pub command: Command,
    pub rect: Rect,
    pub label: String,
    pub enabled: bool,
}

#[derive(Clone, Debug)]
pub struct NameLayout {
    pub field: Rect,
    pub accept: Rect,
    pub cancel: Rect,
}

#[derive(Clone, Debug)]
pub struct ConfirmLayout<A = Unsaved> {
    pub answers: Vec<(A, Rect, String)>,
}

impl<A: Copy> ConfirmLayout<A> {
    fn from_question(question: &Question<A>, buttons: &[Rect]) -> Self {
        Self {
            answers: question
                .choices()
                .iter()
                .zip(buttons)
                .map(|(choice, rect)| (choice.answer, *rect, choice.label.clone()))
                .collect(),
        }
    }

    fn answer_at(&self, x: f64, y: f64) -> Option<A> {
        self.answers
            .iter()
            .find(|(_, rect, _)| rect.holds(x, y))
            .map(|(answer, _, _)| *answer)
    }

    fn controls(&self, wrap: fn(A) -> Control) -> Vec<Control> {
        self.answers
            .iter()
            .map(|(answer, _, _)| wrap(*answer))
            .collect()
    }
}

fn question_buttons<A: Copy>(question: &Question<A>) -> Vec<dialog::Button<'_>> {
    question
        .choices()
        .iter()
        .map(|choice| dialog::Button::new(&choice.label, choice.look))
        .collect()
}

fn question_spec<'a, A: Copy>(
    question: &'a Question<A>,
    answers: &'a [dialog::Button<'a>],
) -> dialog::Spec<'a> {
    dialog::Spec::new(question.title(), question.message(), answers)
        .focused(Some(question.focused()))
}

#[derive(Clone, Debug)]
pub enum PanelLayout {
    Name(NameLayout),
    Confirm(ConfirmLayout),
    Action(ConfirmLayout<ActionAnswer>),
}

/// A panel standing over the window: the shared question, and Notepad's own
/// controls on it in buffer pixels.
#[derive(Clone, Debug)]
pub struct ModalLayout {
    /// The shared question in logical pixels, which is what draws it and
    /// describes it.
    pub frame: dialog::Placed,
    /// Its panel in buffer pixels, which is what a press is measured against.
    pub panel: Rect,
    pub inner: PanelLayout,
}

/// Modal buttons in draw order (dismiss/cancel left, confirm action right), styled by
/// destructiveness; Save changes uses the shared dialog answers.
pub fn modal_answers(modal: &Modal) -> Vec<dialog::Button<'_>> {
    match modal {
        Modal::Name(prompt) => {
            vec![
                dialog::Button::plain(crate::messages::text("Cancel")),
                dialog::Button::primary(prompt.accept_label()),
            ]
        }
        Modal::Action { question, .. } => question_buttons(question),
        Modal::Confirm(confirm) => question_buttons(&confirm.question),
    }
}

/// What a panel says, as the shared question asks it, with the focus on the
/// answer Enter gives.
pub fn modal_spec<'a>(modal: &'a Modal, answers: &'a [dialog::Button<'a>]) -> dialog::Spec<'a> {
    match modal {
        Modal::Name(prompt) => dialog::Spec::new(&prompt.title, &prompt.detail, answers)
            .complaint(prompt.complaint.as_deref())
            .content(dialog::Content::exactly(chrome_line() + 10)),
        Modal::Action { question, .. } => question_spec(question, answers),
        Modal::Confirm(confirm) => question_spec(&confirm.question, answers),
    }
}

/// How wide a panel whose answers are `answers` has to be for them to stand
/// side by side, and never narrower than a question is.
pub fn answers_width(answers: &[dialog::Button], text: &seeddesk_app_drawing::text::Text) -> i32 {
    let style = dialog::DialogStyle::standard();
    let needed = answers
        .iter()
        .map(|answer| {
            (text.measure(answer.label, style.text_size) + style.button_padding * 2)
                .max(style.button_least)
                + style.gap
        })
        .sum::<i32>()
        + style.padding * 2;
    needed.max(dialog::standard_width())
}

#[derive(Clone, Copy, Debug)]
pub struct SyntaxName {
    pub rect: Rect,
    pub name: &'static str,
}

#[derive(Clone, Debug)]
pub struct Layout {
    pub editor_font: crate::editor::EditorFont,
    /// Every command as it stood when this was laid out, which the toolbar is placed, drawn and
    /// described from.
    pub commands: std::rc::Rc<seeddesk_app_documents::commands::Table<Command>>,
    pub inactive: Vec<Rect>,
    pub window: Rect,
    pub tabs: TabStrip,
    pub tab_ids: Vec<(String, bool)>,
    pub toolbar: Rect,
    pub tools: Vec<ToolButton>,
    pub caret_readout: Rect,
    /// Whether pressing the readout asks for a line to go to, which it does
    /// wherever it says where the caret is.
    pub readout_goes: bool,
    pub notice: Option<NoticeBand>,
    pub find: Option<find_bar::Placed>,
    pub editor: Rect,
    pub gutter: Rect,
    pub text: Rect,
    pub vertical: Option<Scrollbar>,
    pub horizontal: Option<Scrollbar>,
    pub status: StatusLine,
    /// **Cancel** at the far end of the status line, while a text command
    /// runs on the tab in front.
    pub cancel_tool: Option<Rect>,
    /// What the text in front is coloured as, at the far end of the status line, where pressing
    /// it lists the others. Pictures have none.
    pub syntax: Option<SyntaxName>,
    pub modal: Option<ModalLayout>,
    pub spelling: Option<crate::spelling_panel::Placed>,
    /// One line of editor text, top to top.
    pub line_height: i32,
    pub advance: i32,
    /// The pixel size the editor's text is drawn at.
    pub editor_size: i32,
    pub comparison: Option<ComparisonPanes>,
    /// Where a rendered Markdown page is drawn, while one is shown.
    pub page: Option<Rect>,
    /// The marks showing unchanged lines a captured comparison left out,
    /// each with the line of the right side it stands beside.
    pub expanders: Vec<(usize, Rect)>,
    /// The tooltip naming a tab's file, while it is shown. Unlike everything
    /// else here it is measured in logical pixels, as every shared tooltip is.
    pub tab_tip: Option<tooltip::Tooltip>,
    /// The menu a right click or the Menu key opened, in logical pixels like
    /// every shared menu.
    pub menu: Option<menu::Placed>,
}

impl Layout {
    /// How many whole rows of text fit in the editor. A row is one line until
    /// long lines are broken to fit, and one piece of a line after that.
    pub fn visible_rows(&self) -> usize {
        usize::try_from(self.text.height / self.line_height.max(1)).unwrap_or(0)
    }

    pub fn visible_columns(&self) -> usize {
        usize::try_from(self.text.width / self.advance.max(1)).unwrap_or(0)
    }
}

pub const LAYOUT_DEFINITION: WidgetSource = widget_source!(Definition);

pub const COMPARISON_SPLIT: WidgetSource = widget_source!(Definition);

pub fn comparison_sizes() -> Sizes {
    use seeddesk_ui::appearance::metric;
    Sizes::share(0.5, metric(120), i32::MAX, metric(120), metric(120))
}

/// The divider between the two sides of a comparison: the shared one, two
/// logical pixels wide as the line between them has always been.
pub fn comparison_style() -> SplitStyle {
    SplitStyle {
        thickness: 2,
        ..SplitStyle::standard()
    }
}

#[cfg(test)]
thread_local! { static LAYOUTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
/// How often a window was laid out on this thread since last asked.
#[cfg(test)]
pub(crate) fn take_layouts() -> usize {
    LAYOUTS.with(|made| made.replace(0))
}

/// Measures the window and breaks the active tab into display rows at the measured text width.
pub fn layout(app: &mut App, fonts: &mut Fonts) -> Layout {
    #[cfg(test)]
    LAYOUTS.with(|made| made.set(made.get() + 1));
    app.settle_context_menu();
    app.settle_replace();
    let mut layout = lay_out_bands(app, fonts);
    let syntax = layout
        .syntax
        .map(|syntax| logical(syntax.rect, app.scale.max(1)));
    layout.menu = app.place_context_menu(&fonts.text, syntax);
    layout.tab_tip = tab_tip(app, &layout, fonts);
    let now = seeddesk_ui::clock::behaviour();
    app.notice_viewport = layout
        .notice
        .as_ref()
        .map_or(Rect::EMPTY, |band| band.viewport);
    if let Some(panes) = layout.comparison {
        app.reference_columns =
            usize::try_from(panes.left_text.width / layout.advance.max(1)).map_or(1, |n| n.max(1));
    }
    let cause = layout.notice.as_ref().map(|band| {
        (
            band.message.clone(),
            band.buttons.iter().map(|b| b.control.clone()).collect(),
        )
    });
    let mut targets = vec![(Control::Editor, layout.editor)];
    if let Some(panes) = layout.comparison {
        targets.push((Control::ComparisonDivider, panes.split.divider));
        targets.push((Control::Reference, panes.left_text));
    }
    if let Some(band) = &layout.notice {
        if let Some(bar) = band.scrollbar {
            targets.push((Control::NoticeScrollbar, bar.track));
        }
        targets.extend(
            band.buttons
                .iter()
                .map(|b| (b.control.clone(), b.rect.intersect(band.answers))),
        );
    }
    if let Some(band) = layout.find {
        targets.extend(
            band.bar
                .parts()
                .into_iter()
                .map(|(part, rect)| (Control::Find(part), band.device(rect))),
        );
    }
    if let Some(bar) = layout.vertical {
        targets.push((Control::VerticalScrollbar, bar.track));
    }
    if let Some(bar) = layout.horizontal {
        targets.push((Control::HorizontalScrollbar, bar.track));
    }
    if let Some(placed) = &layout.spelling {
        for (answer, rect) in placed.answers.iter().zip(&placed.device.buttons) {
            targets.push((
                Control::Spelling(crate::spelling_panel::Part::Answer(*answer)),
                *rect,
            ));
        }
        targets.extend(placed.suggestions.iter().enumerate().map(|(index, rect)| {
            (
                Control::Spelling(crate::spelling_panel::Part::Suggestion(index)),
                *rect,
            )
        }));
    }
    targets.extend(
        layout
            .expanders
            .iter()
            .map(|(line, area)| (Control::Expander(*line), *area)),
    );
    app.moved_controls.observe(cause, targets, now);
    layout.inactive = app.moved_controls.inactive_rects(now).copied().collect();
    layout
}

fn lay_out_bands(app: &mut App, fonts: &mut Fonts) -> Layout {
    let scale = app.scale.max(1);
    let unit = |logical: i32| logical * scale;
    // The window's own words are measured at the screen's scale, as they are
    // drawn; everything they decide is a whole number of logical pixels.
    fonts.text.set_scale(scale);
    let editor_size = unit(app.editor_text_size());
    let line = unit(chrome_line());
    let editor_metrics = fonts.metrics(editor_size);
    let window = Rect::new(0, 0, app.width.max(1), app.height.max(1));

    app.sync_tabs(false);
    let tab_height = line + unit(14);
    let tab_bar = Rect::new(0, 0, window.width, tab_height);
    let mut tabs = tabs::lay_out(
        &fonts.text,
        tab_bar,
        &strip_tabs(app),
        &tab_style(scale),
        Placement {
            new_tab: !app.viewer(),
            scroll: app.tab_scroll,
            ..Placement::default()
        },
    );

    if let Some(held) = &app.tab_geometry {
        if app.tabs_held()
            && held.area == tabs.area
            && held.scale == tabs.scale
            && held.slots.len() == tabs.slots.len()
        {
            let fresh = tabs;
            tabs = held.clone();
            tabs.chosen = fresh.chosen;
            for (slot, next) in tabs.slots.iter_mut().zip(&fresh.slots) {
                let shift = slot.area.x - next.area.x;
                let right = slot.label.right();
                slot.label.x = next.label.x + shift;
                slot.label.width = (right - slot.label.x).max(0);
                slot.dot = next.dot.map(|mut dot| {
                    dot.x += shift;
                    dot
                });
            }
        }
    }
    for (slot, tab) in tabs.slots.iter_mut().zip(&app.shown_tabs) {
        if !tab.available {
            slot.close = None;
        }
    }
    app.tab_geometry = Some(tabs.clone());
    let toolbar_height = line + unit(12);
    let toolbar = Rect::new(0, tab_bar.bottom(), window.width, toolbar_height);
    let readout_width = unit(readout_width(app, fonts, toolbar.width / scale));
    let caret_readout = Rect::new(
        (toolbar.right() - unit(4) - readout_width).max(0),
        toolbar.y + unit(4),
        readout_width,
        (toolbar.height - unit(8)).max(0),
    );
    let commands = std::rc::Rc::new(app.command_table());
    let tools = lay_out_tools(&commands, fonts, toolbar, caret_readout, scale);
    let readout_goes = app.picture().is_none() && app.active_tab().is_some();

    let (status, cancel_tool, syntax) = status_line(app, fonts, window, scale);

    let mut notice = app.active_tab().and_then(|tab| {
        lay_out_notice(
            tab,
            fonts,
            Rect::new(
                0,
                toolbar.bottom(),
                window.width,
                (status.area.y - toolbar.bottom()).max(0) / 2,
            ),
            scale,
            app.pending_read(),
        )
    });

    if let Some(band) = &mut notice {
        app.notice_extent = band.extent;
        app.notice_scroll.clamp(band.extent);
        let offset = app.notice_scroll.offset() as i32;
        band.message_rect = band.message_rect.offset(0, -offset);
        if band.answers == band.viewport {
            for button in &mut band.buttons {
                button.rect = button.rect.offset(0, -offset);
            }
        }
        band.scrollbar = band.extent.scrolls().then(|| {
            app.notice_scroll.bar(
                Rect::new(
                    band.rect.right() - unit(10),
                    band.viewport.y,
                    unit(8),
                    band.viewport.height,
                ),
                band.extent,
            )
        });
    }
    let below_notice = notice
        .as_ref()
        .map_or(toolbar.bottom(), |band| band.rect.bottom());
    let find = app.find.is_open().then(|| {
        let tall = find_bar::height_for(&fonts.text, window.width / scale, &app.find);
        let rect = Rect::new(0, below_notice, window.width, unit(tall));
        find_bar::Placed::new(&fonts.text, rect, scale, &app.find)
    });
    let editor_top = find
        .as_ref()
        .map_or(below_notice, |band| band.area.bottom());
    let editor = Rect::new(
        0,
        editor_top,
        window.width,
        (status.area.y - editor_top).max(unit(20)),
    );
    let bar_thickness = unit(10);

    let (gutter, text, vertical, horizontal, comparison, page) =
        if app.active_tab().is_some_and(Tab::rendering) {
            let margin = unit(PAGE_MARGIN);
            let area = Rect::new(
                editor.x,
                editor.y,
                (editor.width - bar_thickness).max(0),
                editor.height,
            );
            let width = (area.width - 2 * margin).max(unit(40));
            if let Some(tab) = app.active_tab_mut() {
                tab.fit_markdown(fonts, width, editor_size, scale);
            }
            app.page_measured();
            let page_height = app
                .active_tab()
                .and_then(Tab::page)
                .map_or(0, |page| page.height)
                + 2 * margin;
            let extent = Extent::pixels(page_height, area.height);
            let scroll = app.active_tab_mut().map_or_else(ScrollView::new, |tab| {
                tab.markdown_scroll.clamp(extent);
                tab.markdown_scroll
            });
            let vertical = extent.scrolls().then(|| {
                scroll.bar(
                    Rect::new(area.right(), area.y, bar_thickness, area.height),
                    extent,
                )
            });
            (
                Rect::new(editor.x, editor.y, 0, editor.height),
                area,
                vertical,
                None,
                None,
                Some(area),
            )
        } else if app.picture().is_some() {
            (Rect::EMPTY, editor, None, None, None, None)
        } else {
            let comparing = app.active_tab().is_some_and(|tab| tab.comparison.is_some());
            let (body, header) = if comparing {
                let height = line + unit(8);
                (
                    Rect::new(
                        editor.x,
                        editor.y + height,
                        editor.width,
                        (editor.height - height).max(0),
                    ),
                    Some(Rect::new(editor.x, editor.y, editor.width, height)),
                )
            } else {
                (editor, None)
            };

            let digits = app.active_tab().map_or(1, |tab| {
                let left = tab
                    .comparison
                    .as_ref()
                    .map_or(0, |comparison| comparison.left.line_count());
                decimal_digits(
                    tab.comparison
                        .as_ref()
                        .and_then(|view| view.numbers.as_ref())
                        .map_or(tab.document.line_count().max(left), |numbers| {
                            numbers.largest
                        }),
                )
            });
            let gutter_width = editor_metrics.advance * (digits + 1) + unit(10);
            let split =
                comparing.then(|| app.compare_split.layout(editor, scale, &comparison_style()));
            let (pane, left_pane) = match split {
                Some(split) => (
                    Rect::new(split.second.x, body.y, split.second.width, body.height),
                    Some(Rect::new(
                        split.first.x,
                        body.y,
                        split.first.width,
                        body.height,
                    )),
                ),
                None => (body, None),
            };
            let gutter = Rect::new(
                pane.x,
                pane.y,
                gutter_width.min(pane.width / 3),
                pane.height,
            );

            let tab_state = app.active_tab();
            let longest = tab_state.map_or(0, Tab::longest_line);
            let text_full = Rect::new(
                gutter.right(),
                pane.y,
                (pane.right() - gutter.right()).max(0),
                pane.height,
            );
            let fitting_rows =
                |height: i32| usize::try_from(height / editor_metrics.height.max(1)).unwrap_or(0);
            let fitting_columns =
                |width: i32| usize::try_from(width / editor_metrics.advance.max(1)).unwrap_or(0);

            let fit = |width: i32| crate::wrap::Fit {
                columns: fitting_columns(width),
                pixels: width,
                size: editor_size,
                font: fonts.editor_font(),
            };
            let mut text = text_full;
            if app.wrapping() {
                // Wrapped lines never overflow horizontally, so the only question is whether the
                // vertical bar takes room from them. The answer is kept apart from the rows the
                // text is drawn on, which are narrower once it is yes.
                if app.overflows(&fit(text_full.width), fitting_rows(text_full.height)) {
                    text = Rect::new(
                        text_full.x,
                        text_full.y,
                        (text_full.width - bar_thickness).max(0),
                        text_full.height,
                    );
                }
            } else {
                let content_rows = app.lay_out_rows(fit(text_full.width));
                // Each scrollbar takes room from the text, which can bring the other
                // one out; measuring twice is what settles that without a loop.
                for _ in 0..2 {
                    let needs_vertical = content_rows > fitting_rows(text.height);
                    let needs_horizontal = longest > fitting_columns(text.width);
                    text = Rect::new(
                        text_full.x,
                        text_full.y,
                        text_full.width - if needs_vertical { bar_thickness } else { 0 },
                        text_full.height - if needs_horizontal { bar_thickness } else { 0 },
                    );
                }
            }

            let rows = fitting_rows(text.height);
            let columns = fitting_columns(text.width);
            let content_rows = app.lay_out_rows(fit(text.width));
            let vertical = (content_rows > rows).then(|| {
                app.scroll_row.bar(
                    Rect::new(text.right(), text.y, bar_thickness, text.height),
                    crate::app::text_bar(content_rows, rows),
                )
            });
            let horizontal = (!app.wrapping() && longest > columns).then(|| {
                app.scroll_column.bar_across(
                    Rect::new(text.x, text.bottom(), text.width, bar_thickness),
                    crate::app::text_bar(longest, columns),
                )
            });

            let comparison = header
                .zip(left_pane)
                .zip(split)
                .map(|((header, left), split)| {
                    let left_gutter = Rect::new(
                        left.x,
                        left.y,
                        gutter.width.min(left.width / 3),
                        left.height,
                    );
                    let left_text = Rect::new(
                        left_gutter.right(),
                        left.y,
                        (left.right() - left_gutter.right()).max(0),
                        // The left side ends where the right side's text does, so the
                        // rows of both stand at the same heights.
                        text.height,
                    );
                    ComparisonPanes {
                        header,
                        left_label: Rect::new(
                            header.x + unit(10),
                            header.y,
                            (left.width - unit(20)).max(0),
                            header.height,
                        ),
                        right_label: Rect::new(
                            pane.x + unit(10),
                            header.y,
                            (header.right() - pane.x - unit(20)).max(0),
                            header.height,
                        ),
                        left_gutter,
                        left_text,
                        split,
                    }
                });
            (gutter, text, vertical, horizontal, comparison, None)
        };

    let modal = app
        .modal
        .as_ref()
        .map(|modal| lay_out_modal(modal, fonts, window, scale));

    let expanders = app
        .active_tab()
        .and_then(|tab| Some((tab, tab.diff_pages.as_ref()?)))
        .filter(|(_, pages)| pages.offers_more())
        .map(|(tab, pages)| {
            let top = app.scroll_row.offset();
            let rows = usize::try_from(text.height / editor_metrics.height.max(1)).unwrap_or(0);
            pages
                .gaps()
                .iter()
                .filter_map(|gap| {
                    let row = tab.row_of(tab.document.line_start(gap.line));
                    let down =
                        i32::try_from(row.checked_sub(top).filter(|down| *down < rows)?).ok()?;
                    Some((
                        gap.line,
                        Rect::new(
                            gutter.x,
                            text.y + down * editor_metrics.height,
                            gutter.width,
                            editor_metrics.height,
                        ),
                    ))
                })
                .collect()
        })
        .unwrap_or_default();

    Layout {
        editor_font: fonts.editor_font(),
        commands,
        inactive: Vec::new(),
        window,
        tab_ids: app
            .shown_tabs
            .iter()
            .map(|tab| (tab.id.clone(), tab.available))
            .collect(),
        tabs,
        toolbar,
        tools,
        caret_readout,
        readout_goes,
        notice,
        find,
        editor,
        gutter,
        text,
        vertical,
        horizontal,
        status,
        cancel_tool,
        syntax,
        spelling: app.spelling_panel.layout(app, &fonts.text, window, scale),
        modal,
        line_height: editor_metrics.height,
        advance: editor_metrics.advance,
        editor_size,
        comparison,
        page,
        expanders,
        tab_tip: None,
        menu: None,
    }
}

fn decimal_digits(value: usize) -> i32 {
    let mut digits = 1;
    let mut remaining = value / 10;
    while remaining > 0 {
        digits += 1;
        remaining /= 10;
    }
    digits
}

/// One line of the window's own words with the air around it, in logical
/// pixels: what every band and every button around the document is measured
/// from, so the window grows with the person's text size.
fn chrome_line() -> i32 {
    seeddesk_ui::appearance::metric(18)
}

/// How wide one run of the window's own words is in device pixels: a whole
/// number of logical ones, measured as the shared text draws it.
fn chrome_width(fonts: &Fonts, text: &str, scale: i32) -> i32 {
    fonts.text.measure(text, theme::text_size()) * scale
}

pub const STATUS_DEFINITION: WidgetSource = widget_source!(Definition);

fn status_line(
    app: &App,
    fonts: &Fonts,
    window: Rect,
    scale: i32,
) -> (StatusLine, Option<Rect>, Option<SyntaxName>) {
    let style = status_line::Style::document().at_scale(scale);
    let bar = Rect::new(
        0,
        (window.height - style.height).max(0),
        window.width,
        style.height.min(window.height),
    );
    let status = app.status_words();
    let trouble = status.is_trouble();
    let mut line = Line::new(status);
    if let Some(words) = app.local_note_deletion_words() {
        line = line.lead(Words::plain(words));
    }
    if let Some(words) = app.recent_files_status() {
        line = line.lead(Words::trouble(words));
    }
    if let Some(words) = app.text_tool_words() {
        line = line.lead(Words::plain(words));
    }
    if let Some(tab) = app.active_tab() {
        if let Some(pages) = &tab.diff_pages {
            let progress = if pages.busy() {
                crate::messages::text("Loading a part of the captured changes…").to_owned()
            } else {
                pages.caption()
            };
            line = if trouble {
                line.detail(Words::faint(progress))
            } else {
                line.lead(Words::plain(progress))
            };
        } else if let Some(heading) = app
            .picture()
            .and_then(crate::pictures::View::revision_label)
        {
            line = line.detail(Words::faint(heading));
        } else {
            line = line.detail(Words::faint(tab.subtitle()));
        }
    }
    // The buttons at the far end stand beside each other, the last one first.
    let mut end = bar.right() - style.padding;
    let mut place = |width: i32| {
        let rect = Rect::new(
            end - width,
            bar.y + 2 * scale,
            width,
            (bar.height - 4 * scale).max(0),
        );
        end = rect.x - 4 * scale;
        rect
    };
    let syntax = app
        .active_tab()
        .filter(|tab| tab.pictures.is_none())
        .map(|tab| {
            let name = tab.syntax().name();
            let words = fonts.text.measure(name, theme::small_text_size()) + 2 * READOUT_INSET;
            SyntaxName {
                rect: place((words * scale).min(bar.width * 2 / 5)),
                name,
            }
        });
    let cancel = app
        .authoring_pending()
        .then(|| place(chrome_width(fonts, crate::messages::text("Cancel"), scale) + 24 * scale));
    if let Some(first) = cancel.or(syntax.map(|syntax| syntax.rect)) {
        line = line.keep(bar.right() - style.padding - first.x);
    }
    (
        status_line::lay_out(&fonts.text, bar, line, &style),
        cancel,
        syntax,
    )
}

pub const CANCEL_TOOL_DRAW: WidgetSource = widget_source!(Draw);
pub const SYNTAX_DRAW: WidgetSource = widget_source!(Draw);

/// Converts a buffer-pixel rect to logical pixels; lossless for whole-logical-pixel boxes and
/// floors partially scrolled offsets (e.g. tabs) to their starting logical pixel.
pub fn logical(rect: Rect, scale: i32) -> Rect {
    let scale = scale.max(1);
    Rect::new(
        rect.x.div_euclid(scale),
        rect.y.div_euclid(scale),
        rect.width / scale,
        rect.height / scale,
    )
}

pub fn strip_tabs(app: &App) -> Vec<tabs::Tab<'_>> {
    let active_id = app.active_tab().map(|tab| tab.record.id.as_str());
    app.shown_tabs
        .iter()
        .map(|tab| {
            let state = if tab.available {
                ButtonState::Idle
            } else {
                ButtonState::Disabled
            };
            tabs::Tab::new(&tab.title)
                .chosen(active_id == Some(tab.id.as_str()))
                .marked(tab.marked.then_some(role_modified()))
                .state(state)
                .close_state(state)
        })
        .collect()
}

pub fn tab_style(scale: i32) -> TabStyle {
    TabStyle::document().scaled(scale)
}

/// The air at either end of the caret readout and of the syntax's name, inside their buttons.
const READOUT_INSET: i32 = 4;

/// How wide the caret readout is, in logical pixels, in a toolbar this wide. Its figures count as
/// wide as each other, so the commands beside it stay put until there is one more of them, and
/// the commands always keep a good part of a narrow window.
fn readout_width(app: &App, fonts: &Fonts, toolbar: i32) -> i32 {
    let widest: String = app
        .caret_readout()
        .chars()
        .map(|c| if c.is_ascii_digit() { '0' } else { c })
        .collect();
    let needed = fonts.text.measure(&widest, theme::text_size()) + 2 * READOUT_INSET;
    needed.max(144).min(toolbar * 3 / 5)
}

/// Where the commands stand: the toolbar up to the caret readout.
pub fn command_toolbar_area(toolbar: Rect, caret_readout: Rect, scale: i32) -> Rect {
    let x = toolbar.x / scale + 8;
    Rect::new(
        x,
        toolbar.y / scale + 4,
        (caret_readout.x / scale - x).max(0),
        (toolbar.height / scale - 8).max(0),
    )
}

fn lay_out_tools(
    table: &seeddesk_app_documents::commands::Table<Command>,
    fonts: &Fonts,
    toolbar: Rect,
    caret_readout: Rect,
    scale: i32,
) -> Vec<ToolButton> {
    let logical = command_toolbar_area(toolbar, caret_readout, scale);
    table
        .toolbar(logical, &fonts.toolbar)
        .buttons
        .into_iter()
        .map(|(command, rect)| {
            let entry = table.get(command).unwrap();
            ToolButton {
                command,
                rect: Rect::new(
                    rect.x * scale,
                    rect.y * scale,
                    rect.width * scale,
                    rect.height * scale,
                ),
                label: entry.name.clone(),
                enabled: entry.enabled,
            }
        })
        .collect()
}

/// Two things a notice says, one after the other, whether or not the first ends its sentence.
fn joined(first: &str, second: &str) -> String {
    let stop = if first.ends_with(['.', '!', '?', '…', '。']) {
        ""
    } else {
        "."
    };
    format!("{first}{stop} {second}")
}

fn content_notice(tab: &Tab) -> Option<(String, Vec<(Control, &'static str)>)> {
    use crate::app::ContentState;
    let mut notice = match &tab.content_state {
        ContentState::Loading => Some((tab.recovery_notice.as_ref().map(crate::messages::Notice::render).unwrap_or_else(|| crate::messages::text("Loading this tab's text from its file…").into()), vec![(Control::RetryNote, crate::messages::text("Retry"))])),
        ContentState::Unreadable(reason) => Some((reason.render(), vec![(Control::RetryNote, crate::messages::text("Retry"))])),
        ContentState::Damaged => Some((crate::messages::text("Damaged text — read only. The original bytes are kept; copy the text or save it as a new note.").into(), vec![(Control::SaveNewNote, crate::messages::text("Save as new note"))])),
        ContentState::Ready => {
            if let Some(failure) = &tab.save_failure {
                let message = tab.recovery_notice.as_ref().map_or_else(|| failure.render(), |note| joined(&failure.render(), &note.render()));
                let retry = if tab.failed_save_destination().is_some() { Control::RetryFailedSave } else { Control::Command(Command::Save) };
                let controls = vec![(retry, crate::messages::text("Retry"))];
                let message = if let Some(protection) = tab.protection_notice() {
                    joined(&message, &protection)
                } else { message };
                Some((message, controls))
            } else if let Some(message) = tab.protection_notice() {
                Some((message, vec![(Control::RetryProtection, crate::messages::text("Retry"))]))
            } else if tab.disk_change.is_none() && tab.comparison.is_none() {
                tab.recovery_notice.as_ref().map(|message| (message.render(), Vec::new()))
            } else {
                None
            }
        },
    };
    if tab.record.recovered && tab.record.backing.is_local() {
        let (_, controls) = notice.get_or_insert_with(|| (
            crate::messages::text("This text was recovered after a storage problem. Review it before choosing where to save it.").into(), Vec::new(),
        ));
        controls.push((
            Control::DiscardRecoveredCopy,
            crate::messages::text("Discard recovered copy"),
        ));
    }
    notice
}

fn lay_out_notice(
    tab: &Tab,
    fonts: &Fonts,
    rect: Rect,
    scale: i32,
    pending_read: Option<crate::app::PendingRead>,
) -> Option<NoticeBand> {
    let comparison_pending = pending_read.is_some();
    let unit = |logical: i32| logical * scale;
    let content = content_notice(tab);
    let has_content = content.is_some();
    let (message, mut controls): (String, Vec<(Control, &'static str)>) =
        if let Some(notice) = content {
            notice
        } else {
            match (&tab.comparison, &tab.disk_change) {
                (Some(_), Some(change)) if change.reloadable => (
                    change.message.render(),
                    vec![
                        (Control::ReloadFromDisk, crate::messages::text("Reload")),
                        (
                            Control::KeepComparing,
                            crate::messages::text("Keep this view"),
                        ),
                        (
                            Control::CompareWithLeft,
                            crate::messages::text("Compare with left side"),
                        ),
                        (
                            Control::CompareWithRight,
                            crate::messages::text("Compare with right side"),
                        ),
                    ],
                ),
                (Some(_), Some(change)) => (
                    change.message.render(),
                    vec![
                        (
                            Control::KeepComparing,
                            crate::messages::text("Keep this view"),
                        ),
                        (Control::DeclineDisk, crate::messages::text("Decline")),
                    ],
                ),
                // A captured comparison only shows a change made elsewhere:
                // neither side is a file of this tab's to take or keep, and
                // a review needs no band of its own.
                (Some(_), None) if tab.snapshot.is_some() && comparison_pending => {
                    (String::new(), Vec::new())
                }
                (Some(_), None) if tab.snapshot.is_some() => return None,
                (Some(comparison), None) => (
                    comparison_message(comparison),
                    vec![
                        (Control::AcceptDisk, crate::messages::text("Accept")),
                        (Control::DeclineDisk, crate::messages::text("Decline")),
                    ],
                ),
                (None, Some(change)) => {
                    let mut controls = Vec::new();
                    if change.reloadable {
                        controls.push((
                            Control::ShowDifferences,
                            crate::messages::text("Show differences"),
                        ));
                        controls.push((Control::ReloadFromDisk, crate::messages::text("Reload")));
                    }
                    controls.push((Control::KeepMine, crate::messages::text("Keep mine")));
                    (change.message.render(), controls)
                }
                (None, None) if comparison_pending => (String::new(), Vec::new()),
                (None, None) => return None,
            }
        };
    if tab
        .disk_change
        .as_ref()
        .is_some_and(|change| matches!(change.kind, crate::app::DiskKind::Unreadable { .. }))
        && tab.save_failure.is_none()
        && !has_content
    {
        controls.insert(0, (Control::RetryDisk, crate::messages::text("Retry")));
    }
    let message = if tab.content_state == crate::app::ContentState::Ready
        && tab.save_failure.is_none()
        && (tab.disk_change.is_some() || tab.comparison.is_some())
    {
        tab.recovery_notice
            .as_ref()
            .map_or(message.clone(), |note| joined(&message, &note.render()))
    } else {
        message
    };
    let message = if let Some(read) = pending_read {
        let (cancel, pending) = match read {
            crate::app::PendingRead::Comparison => {
                ("Cancel comparison read", "Reading the file for comparison…")
            }
            crate::app::PendingRead::Reload => ("Cancel reload", "Reloading the file…"),
        };
        controls.push((
            Control::Command(Command::CancelComparison),
            crate::messages::text(cancel),
        ));
        let pending = crate::messages::text(pending);
        if message.is_empty() {
            pending.to_owned()
        } else {
            format!("{message} · {pending}")
        }
    } else {
        message
    };
    let rows = notice_rows(fonts, &message, (rect.width / scale - 24).max(0));
    let line = unit(notice_line(fonts));
    let row_count = i32::try_from(rows.len()).unwrap_or(i32::MAX);
    let message_height = line.saturating_mul(row_count.max(1)) + unit(8);
    let area = Rect::new(
        rect.x + unit(8),
        rect.y,
        (rect.width - unit(28)).max(0),
        rect.height,
    );
    let mut places = seeddesk_app_widgets::chip::flow(
        area,
        controls
            .iter()
            .map(|(_, label)| chrome_width(fonts, label, scale) + unit(20)),
        unit(chrome_line() + 4),
        unit(6),
    );
    let answers_height = places.last().map_or(0, |row| row.bottom() - area.y);
    // The air above and below the answers.
    let (above, below) = (unit(4), unit(4));
    let rect = Rect {
        height: (message_height + answers_height + above + below).min(rect.height),
        ..rect
    };
    // The answers stay in sight under a long message, which scrolls above them, as long as that
    // leaves two rows of it to read.
    let message_room = rect.height - answers_height - above - below;
    let pinned = message_room >= message_height.min(2 * line + unit(8));
    let (viewport, answers, content) = if pinned {
        let (message, answers) = rect.split_top(message_room);
        (message, answers, message_height)
    } else {
        let inside = Rect {
            height: (rect.height - below).max(0),
            ..rect
        };
        (inside, inside, message_height + answers_height + above)
    };
    let top = if pinned {
        answers.y
    } else {
        rect.y + message_height
    } + above
        - rect.y;
    for place in &mut places {
        *place = place.offset(0, top);
    }
    let buttons = controls
        .into_iter()
        .zip(places)
        .map(|((control, label), rect)| NoticeButton {
            control,
            label,
            rect,
        })
        .collect();
    Some(NoticeBand {
        rect,
        message,
        message_rect: Rect::new(
            rect.x + unit(12),
            rect.y,
            (rect.width - unit(24)).max(0),
            message_height,
        ),
        viewport,
        answers,
        extent: Extent::pixels(content, viewport.height),
        scrollbar: None,
        buttons,
    })
}

/// A notice's message in rows no wider than `width`, in logical pixels. Painting wraps it again,
/// which is also what makes the rows copy as the sentences they were.
fn notice_rows(fonts: &Fonts, message: &str, width: i32) -> Vec<String> {
    seeddesk_app_drawing::text::wrap(&fonts.text, message, width.max(1), theme::text_size())
}

/// The height of one row of a notice's message, in logical pixels.
fn notice_line(fonts: &Fonts) -> i32 {
    chrome_line().max(fonts.text.line_height(theme::text_size()))
}

/// What the two sides of a comparison are called, where the window draws them and where it
/// describes them.
pub struct ComparisonNames {
    pub left: &'static str,
    pub right: &'static str,
    pub header: &'static str,
    pub left_gutter: &'static str,
    /// The two sides as the divider between them names them.
    pub divides: (&'static str, &'static str),
    /// The right side's text, which is typed into unless the comparison was captured.
    pub right_text: &'static str,
}

/// A captured comparison shows a change made elsewhere; any other one holds your own version
/// beside the file.
pub fn comparison_names(tab: &Tab) -> ComparisonNames {
    use crate::messages::text;
    if tab.snapshot.is_some() {
        ComparisonNames {
            left: text("Before — read only"),
            right: text("After — read only"),
            header: text("Comparing the versions before and after the change"),
            left_gutter: text("Line numbers before the change"),
            divides: (text("the version before"), text("the version after")),
            right_text: text("After — read only"),
        }
    } else {
        ComparisonNames {
            left: text("Your version — read only"),
            right: text("On disk now — edit and save it here"),
            header: text("Comparing your version with the file on disk"),
            left_gutter: text("Line numbers of your version"),
            divides: (text("your version"), text("the file on disk")),
            right_text: text("Text editing area"),
        }
    }
}

fn comparison_message(comparison: &crate::app::Comparison) -> String {
    let (out, came) = crate::diff::tally(comparison.rows());
    let removed = crate::messages::plural(
        "comparison.removed",
        out as u64,
        &[("count", &regional::integer(out))],
    );
    let added = crate::messages::plural(
        "comparison.added",
        came as u64,
        &[("count", &regional::integer(came))],
    );
    crate::messages::format(
        "comparison.summary",
        &[("removed", &removed), ("added", &added)],
    )
}

fn lay_out_modal(modal: &Modal, fonts: &Fonts, window: Rect, scale: i32) -> ModalLayout {
    let answers = modal_answers(modal);
    let frame = dialog::layout(
        logical(window, scale),
        &fonts.text,
        &modal_spec(modal, &answers).width(answers_width(&answers, &fonts.text)),
        &dialog::DialogStyle::standard(),
    );
    let device = frame.scaled(scale);
    let inner = match modal {
        Modal::Name(_) => PanelLayout::Name(NameLayout {
            field: device.content,
            cancel: device.buttons[0],
            accept: device.buttons[device.buttons.len() - 1],
        }),
        Modal::Action { question, .. } => {
            PanelLayout::Action(ConfirmLayout::from_question(question, &device.buttons))
        }
        Modal::Confirm(confirm) => PanelLayout::Confirm(ConfirmLayout::from_question(
            &confirm.question,
            &device.buttons,
        )),
    };
    ModalLayout {
        frame,
        panel: device.panel,
        inner,
    }
}

pub const HIT_TEST: WidgetSource = widget_source!(HitTest);

pub fn control_at(layout: &Layout, x: f64, y: f64) -> Option<Control> {
    if let Some(placed) = &layout.spelling {
        return Some(Control::Spelling(
            crate::spelling_panel::SpellingPanel::part_at(placed, x, y),
        ));
    }

    if let Some(modal) = &layout.modal {
        if !modal.panel.holds(x, y) {
            return Some(Control::Scrim);
        }
        return Some(match &modal.inner {
            PanelLayout::Name(name) => {
                if name.field.holds(x, y) {
                    Control::ModalField
                } else if name.accept.holds(x, y) {
                    Control::ModalAccept
                } else if name.cancel.holds(x, y) {
                    Control::ModalCancel
                } else {
                    Control::ModalPanel
                }
            }
            PanelLayout::Action(confirm) => confirm
                .answer_at(x, y)
                .map_or(Control::ModalPanel, Control::ActionAnswer),
            PanelLayout::Confirm(confirm) => confirm
                .answer_at(x, y)
                .map_or(Control::ModalPanel, Control::ModalAnswer),
        });
    }

    if layout.inactive.iter().any(|rect| rect.holds(x, y)) {
        return None;
    }
    if layout.cancel_tool.is_some_and(|cancel| cancel.holds(x, y)) {
        return Some(Control::Command(Command::CancelTextOperation));
    }
    if layout.syntax.is_some_and(|syntax| syntax.rect.holds(x, y)) {
        return Some(Control::Command(Command::ChooseSyntax));
    }
    if layout.tabs.holds(x, y) {
        return layout.tabs.part_at(x, y).and_then(|part| match part {
            Part::Tab(index) => layout
                .tab_ids
                .get(index)
                .filter(|(_, available)| *available)
                .map(|(id, _)| Control::Tab(id.clone())),
            Part::Close(index) => layout
                .tab_ids
                .get(index)
                .filter(|(_, available)| *available)
                .map(|(id, _)| Control::CloseTab(id.clone())),
            Part::NewTab => Some(Control::NewTab),
            Part::Empty => Some(Control::EmptyTabStrip),
        });
    }
    if let Some(button) = layout
        .tools
        .iter()
        .find(|button| button.rect.holds(x, y) && button.enabled)
    {
        return Some(Control::Command(button.command));
    }
    if layout.readout_goes && layout.caret_readout.holds(x, y) {
        return Some(Control::Command(Command::GoToLine));
    }
    if let Some(notice) = &layout.notice {
        if let Some(button) = notice
            .buttons
            .iter()
            .find(|button| button.rect.intersect(notice.answers).holds(x, y))
        {
            return Some(button.control.clone());
        }
        if notice.scrollbar.is_some_and(|bar| bar.track.holds(x, y)) {
            return Some(Control::NoticeScrollbar);
        }
    }
    if let Some(part) = layout.find.and_then(|band| band.part_at(x, y)) {
        return Some(Control::Find(part));
    }
    if layout.vertical.is_some_and(|bar| bar.track.holds(x, y)) {
        return Some(Control::VerticalScrollbar);
    }
    if layout.horizontal.is_some_and(|bar| bar.track.holds(x, y)) {
        return Some(Control::HorizontalScrollbar);
    }
    if let Some((line, _)) = layout.expanders.iter().find(|(_, area)| area.holds(x, y)) {
        return Some(Control::Expander(*line));
    }
    if let Some(panes) = layout.comparison {
        if panes.split.grip.holds(x, y) {
            return Some(Control::ComparisonDivider);
        }
        if panes.left_text.holds(x, y) || panes.left_gutter.holds(x, y) {
            return Some(Control::Reference);
        }
        if panes.header.holds(x, y) {
            return None;
        }
    }
    if layout.editor.holds(x, y) {
        return Some(Control::Editor);
    }
    None
}

pub fn offset_at(app: &App, layout: &Layout, x: f64, y: f64) -> Option<usize> {
    let (index, _) = row_and_column_at(app, layout, x, y)?;
    if let Some(row) = app.composition_row(layout, index) {
        return Some(app.composition_overlay()?.display_to_source(row.hit(x)));
    }
    crate::editor::row_text(app, layout, app.composition_source_row(index)?).map(|row| row.hit(x))
}

/// Shape the retained reference using the original diff row and shared scroll.
/// The returned source offsets stay UTF-8 bytes, including expanded tabs and bidi.
pub fn reference_row(app: &App, layout: &Layout, index: usize) -> Option<crate::editor::RowText> {
    let panes = layout.comparison?;
    let comparison = app.active_tab()?.comparison.as_ref()?;
    let line = comparison.rows().get(index)?.left?;
    let mut row = crate::editor::document_row(
        &comparison.left,
        &comparison.editor_cache,
        layout,
        index,
        Row {
            line,
            ..Row::default()
        },
        0..comparison.left.line(line).len(),
        app.scroll_row.offset(),
        app.scroll_column.offset(),
    )?;
    row.x += panes.left_text.x - layout.text.x;
    row.y =
        panes.left_text.y + (index as i32 - app.scroll_row.offset() as i32) * layout.line_height;
    Some(row)
}

/// A point of the immutable side, mapped through diff rows rather than the draft.
/// Empty alignment rows select no text; dragging resumes at the next real row.
pub fn reference_offset_at(app: &App, layout: &Layout, x: f64, y: f64) -> Option<usize> {
    let panes = layout.comparison?;
    let comparison = app.active_tab()?.comparison.as_ref()?;
    let down = ((y - f64::from(panes.left_text.y)) / f64::from(layout.line_height.max(1))).floor();
    let index = app
        .scroll_row
        .offset()
        .saturating_add_signed(down.clamp(-1_000_000.0, 1_000_000.0) as isize)
        .min(comparison.rows().len().saturating_sub(1));
    Some(reference_row(app, layout, index)?.hit(x))
}

pub fn page_offset_at(app: &App, layout: &Layout, x: f64, y: f64) -> Option<usize> {
    let (across, down) = page_point(app, layout, x, y)?;
    app.active_tab()?.page()?.offset_at(across, down)
}

/// Where one window point stands on the rendered page in front, in the
/// page's own pixels, while a page is shown.
pub fn page_point(app: &App, layout: &Layout, x: f64, y: f64) -> Option<(i32, i32)> {
    let area = layout.page?;
    let tab = app.active_tab()?;
    let margin = PAGE_MARGIN * app.scale.max(1);
    let across = x as i32 - (area.x + margin);
    let down = y as i32 - (area.y + margin) + tab.markdown_scroll.pixels();
    Some((across, down))
}

/// Returns the text byte offset under a point; unlike `offset_at` (nearest caret gap), returns
/// `None` past a row's last char, in wrapped hanging indent, or on empty comparison rows.
pub fn character_at(app: &App, layout: &Layout, x: f64, y: f64) -> Option<usize> {
    let (index, _) = row_and_column_at(app, layout, x, y)?;
    if let Some(row) = app.composition_row(layout, index) {
        let byte = row.character_at(x)?;
        let overlay = app.composition_overlay()?;
        return (!overlay.preedit.contains(&byte)).then(|| overlay.display_to_source(byte));
    }
    let row = crate::editor::row_text(app, layout, app.composition_source_row(index)?)?;
    row.character_at(x)
}

/// One editor point as the row on screen and the display column across it
/// that it stands on.
pub fn row_and_column_at(app: &App, layout: &Layout, x: f64, y: f64) -> Option<(usize, usize)> {
    let tab = app.active_tab()?;
    let down = ((y - f64::from(layout.text.y)) / f64::from(layout.line_height.max(1))).floor();
    let row = app
        .scroll_row
        .offset()
        .saturating_add_signed(down.clamp(-1_000_000.0, 1_000_000.0) as isize)
        .min(app.composition_row_count(tab.row_count()).saturating_sub(1));
    let across = (x - f64::from(layout.text.x)) / f64::from(layout.advance.max(1));
    let column = app
        .scroll_column
        .offset()
        .saturating_add_signed(across.clamp(-1_000_000.0, 1_000_000.0).round() as isize);
    Some((row, column))
}

/// Expand one line's tabs into the spaces they stand for, so drawing and
/// measuring see the same characters the columns were counted in.
pub fn expanded_line(line: &str) -> String {
    expanded_fragment(line, 0).into_owned()
}

#[cfg(test)]
thread_local! { static EXPANDED_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
#[cfg(test)]
pub(crate) fn note_expanded(bytes: usize) {
    EXPANDED_BYTES.with(|count| count.set(count.get().saturating_add(bytes)));
}

fn expanded_fragment(line: &str, origin: usize) -> std::borrow::Cow<'_, str> {
    #[cfg(test)]
    EXPANDED_BYTES.with(|bytes| bytes.set(bytes.get().saturating_add(line.len())));
    if !line.contains('\t') {
        return std::borrow::Cow::Borrowed(line);
    }
    let mut expanded = String::with_capacity(line.len() + TAB_WIDTH);
    let mut column = origin;
    for character in line.chars() {
        if character == '\t' {
            let stop = TAB_WIDTH - column % TAB_WIDTH;
            expanded.extend(std::iter::repeat_n(' ', stop));
            column += stop;
        } else {
            expanded.push(character);
            column += 1;
        }
    }
    std::borrow::Cow::Owned(expanded)
}

/// The part of one expanded line between two display columns. A tab-expanded
/// line has one character per column, so the columns are counted in characters.
#[cfg(test)]
fn columns_of(expanded: &str, from: usize, to: usize) -> &str {
    let byte_of = |column: usize| {
        expanded
            .char_indices()
            .nth(column)
            .map_or(expanded.len(), |(offset, _)| offset)
    };
    let start = byte_of(from);
    &expanded[start..byte_of(to).max(start)]
}

pub const WINDOW_DRAW: WidgetSource = widget_source!(Draw);
pub const TOOLBAR_DRAW: WidgetSource = widget_source!(Draw);
pub const NOTICE_DRAW: WidgetSource = widget_source!(Draw);
pub const EDITOR_DRAW: WidgetSource = widget_source!(Draw);
pub const MODAL_DRAW: WidgetSource = widget_source!(Draw);
pub const TAB_TIP_DEFINITION: WidgetSource = widget_source!(Definition);

/// The shared tooltip naming a tab's file: just under that tab, inside the
/// window, and the whole path however long, wrapped where the window is too
/// narrow for it.
fn tab_tip(app: &App, layout: &Layout, fonts: &Fonts) -> Option<tooltip::Tooltip> {
    let index = app.tab_tip()?;
    let path = app.tab_tip_text()?;
    let slot = layout.tabs.slot(index)?;
    let scale = app.scale.max(1);
    Some(tooltip::lay_out(
        &fonts.text,
        &tooltip::Tip::words(path),
        logical(slot.area, scale),
        logical(layout.window, scale),
        tooltip::Style::standard(),
    ))
}

/// Who draws the buttons of the toolbar this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolbarButtons {
    /// The shell, over the strip this paints, right after it.
    Shell,
    /// This: while something stands over the window the shell draws no toolbar.
    Window,
}

/// [`paint_with`] for a test that looks at the window without its shell: the toolbar included.
#[cfg(test)]
pub fn paint(app: &App, layout: &Layout, fonts: &mut Fonts, canvas: &mut Canvas) {
    paint_with(app, layout, fonts, canvas, ToolbarButtons::Window);
}

/// Paints window content on a scale-1 buffer-pixel canvas (chrome draws through a scale-adjusted
/// view); the shell paints its toolbar next, then `Application::paint_foreground` draws tab
/// tooltips. A canvas limited to damage is painted there alone, and rows outside it are not even
/// shaped.
pub fn paint_with(
    app: &App,
    layout: &Layout,
    fonts: &mut Fonts,
    canvas: &mut Canvas,
    toolbar: ToolbarButtons,
) {
    let mut painter = Painter {
        app,
        layout,
        fonts,
        canvas,
        scale: app.scale.max(1),
        toolbar,
        #[cfg(test)]
        rows: 0,
    };
    painter.window();
    if layout.modal.is_none() && layout.spelling.is_none() {
        for rect in &layout.inactive {
            painter
                .canvas
                .fill_blended(*rect, theme::role_background(), 0.55);
        }
    }
    #[cfg(test)]
    ROWS_PAINTED.with(|rows| rows.set(rows.get() + painter.rows));
}

#[cfg(test)]
thread_local! { static ROWS_PAINTED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
/// How many rows of text were painted on this thread since last asked.
#[cfg(test)]
pub(crate) fn take_rows_painted() -> usize {
    ROWS_PAINTED.with(|rows| rows.replace(0))
}

/// Where the pointer being over `control` shows, in buffer pixels: empty for what looks the same
/// either way, and nothing for a control this does not place, whose window is then drawn whole.
pub fn hover_area(layout: &Layout, control: &Control) -> Option<Rect> {
    let tab = |id: &String| {
        let index = layout.tab_ids.iter().position(|(shown, _)| shown == id)?;
        layout.tabs.slot(index).map(|slot| slot.area)
    };
    match control {
        Control::Tab(id) | Control::CloseTab(id) => tab(id),
        Control::NewTab => layout.tabs.new_tab,
        Control::Command(Command::CancelTextOperation) if layout.cancel_tool.is_some() => {
            layout.cancel_tool
        }
        Control::Command(Command::ChooseSyntax) => layout.syntax.map(|syntax| syntax.rect),
        Control::Command(command) => layout
            .tools
            .iter()
            .find(|tool| tool.command == *command)
            .map(|tool| tool.rect)
            .or((*command == Command::GoToLine).then_some(layout.caret_readout)),
        Control::Find(part) => {
            let band = layout.find?;
            band.bar
                .parts()
                .into_iter()
                .find(|(shown, _)| shown == part)
                .map(|(_, rect)| band.device(rect))
        }
        Control::Expander(line) => layout
            .expanders
            .iter()
            .find(|(shown, _)| shown == line)
            .map(|(_, area)| *area),
        Control::Editor
        | Control::Reference
        | Control::EmptyTabStrip
        | Control::VerticalScrollbar
        | Control::HorizontalScrollbar
        | Control::NoticeScrollbar
        | Control::ModalPanel
        | Control::ModalField
        | Control::Scrim => Some(Rect::EMPTY),
        control => layout.notice.as_ref().and_then(|notice| {
            notice
                .buttons
                .iter()
                .find(|button| button.control == *control)
                .map(|button| button.rect.intersect(notice.answers))
        }),
    }
}

struct Painter<'a, 'canvas> {
    app: &'a App,
    layout: &'a Layout,
    fonts: &'a mut Fonts,
    canvas: &'a mut Canvas<'canvas>,
    scale: i32,
    toolbar: ToolbarButtons,
    #[cfg(test)]
    rows: usize,
}

impl Painter<'_, '_> {
    /// Draw shared controls and the window's own words: `draw` is handed a
    /// view of the canvas at the screen's scale, the shared text, and the
    /// scale to take this layout's boxes to logical ones with.
    fn chrome<T>(
        &mut self,
        draw: impl FnOnce(&mut Canvas, &seeddesk_app_drawing::text::Text, i32) -> T,
    ) -> T {
        let scale = self.scale;
        let Self { canvas, fonts, .. } = self;
        let text = &fonts.text;
        canvas.at_scale(scale, |canvas| draw(canvas, text, scale))
    }

    fn words(&mut self, rect: Rect, align: Align, colour: u32, words: &str) {
        self.chrome(|canvas, text, scale| {
            text.draw_in(
                canvas,
                logical(rect, scale),
                align,
                words,
                theme::text_size(),
                colour,
            );
        });
    }

    fn text_in(&mut self, clip: Rect, x: i32, baseline: i32, size: i32, colour: u32, text: &str) {
        let Self { canvas, fonts, .. } = self;
        canvas.clipped(clip, |canvas| {
            fonts.draw(canvas, x, baseline, size, colour, text);
        });
    }

    fn state(&self, control: &Control, enabled: bool) -> ButtonState {
        self.app.button_state(control, enabled)
    }

    fn field(&mut self, rect: Rect, field: &seeddesk_app_widgets::field::Field, focused: bool) {
        self.chrome(|canvas, text, scale| {
            let area = logical(rect, scale);
            controls::field_box(canvas, text, area, field_area(area), field, focused, "");
        });
    }

    fn window(&mut self) {
        self.canvas.clear(theme::role_background());
        self.tab_bar();
        self.toolbar();
        if let Some(band) = self.layout.notice.clone() {
            self.notice(&band);
        }
        if let Some(band) = self.layout.find {
            self.find_bar(band);
        }
        if let Some(view) = self.app.picture() {
            view.paint(self.canvas, &self.fonts.text);
        } else {
            self.editor();
        }
        self.layout.status.paint(self.canvas, &self.fonts.text);
        if let Some(SyntaxName { rect, name }) = self.layout.syntax {
            let state = self.state(
                &Control::Command(Command::ChooseSyntax),
                self.app.command_available(Command::ChooseSyntax),
            );
            self.quiet_words(rect, state, name, theme::small_text_size());
        }
        if let Some(cancel) = self.layout.cancel_tool {
            let control = Control::Command(Command::CancelTextOperation);
            let state = self.state(
                &control,
                self.app.command_enabled(Command::CancelTextOperation),
            );
            self.chrome(|canvas, text, scale| {
                controls::button(
                    canvas,
                    text,
                    logical(cancel, scale),
                    crate::messages::text("Cancel"),
                    &controls::ButtonStyle::standard(Look::Plain),
                    state,
                );
            });
        }
        if let Some(modal) = self.layout.modal.clone() {
            self.modal(&modal);
        }
        if let Some(placed) = self.layout.spelling.clone() {
            let app = self.app;
            self.chrome(|canvas, text, scale| {
                app.spelling_panel
                    .paint(app, canvas, text, &placed, scale, |part, enabled| {
                        app.button_state(&Control::Spelling(part), enabled)
                    })
            });
            if let Some(field) = placed.field {
                self.field(field, &app.spelling_panel.replacement.inner, true);
            }
        }
    }

    fn tab_bar(&mut self) {
        let app = self.app;
        let strip: Vec<tabs::Tab<'_>> = strip_tabs(app)
            .into_iter()
            .zip(&app.shown_tabs)
            .map(|(tab, shown)| {
                tab.state(self.state(&Control::Tab(shown.id.clone()), shown.available))
                    .close_state(self.state(&Control::CloseTab(shown.id.clone()), shown.available))
            })
            .collect();
        let new_tab = self.state(&Control::NewTab, true);
        tabs::paint(
            self.canvas,
            &self.fonts.text,
            &self.layout.tabs,
            &strip,
            &tab_style(self.scale),
            new_tab,
        );
        self.layout
            .tabs
            .paint_reorder(self.canvas, &app.tab_reorder);
    }

    fn toolbar(&mut self) {
        let layout = self.layout;
        self.canvas.fill(layout.toolbar, theme::role_chrome());
        if self.toolbar == ToolbarButtons::Window {
            let table = &layout.commands;
            let (pointer, pressed) = self.app.command_pointer();
            let scale = self.scale;
            let Self { canvas, fonts, .. } = &mut *self;
            let text = &fonts.toolbar;
            canvas.at_scale(scale, |canvas| {
                let area = command_toolbar_area(layout.toolbar, layout.caret_readout, scale);
                table
                    .toolbar(area, text)
                    .paint_pressed(canvas, text, table, pointer, pressed, false);
            });
        }
        let readout = self.app.caret_readout();
        let state = if layout.readout_goes {
            self.state(
                &Control::Command(Command::GoToLine),
                self.app.command_available(Command::GoToLine),
            )
        } else {
            ButtonState::Idle
        };
        self.quiet_words(layout.caret_readout, state, &readout, theme::text_size());
    }

    /// Something the window says that is a button all the same, which shows under the pointer.
    fn quiet_words(&mut self, rect: Rect, state: ButtonState, words: &str, size: f32) {
        self.chrome(|canvas, text, scale| {
            let style = controls::ButtonStyle {
                label_inset: READOUT_INSET,
                ..controls::ButtonStyle::standard(Look::Plain)
            };
            let area = logical(rect, scale);
            controls::quiet_button(canvas, area, &style, state, |canvas, area, ink| {
                text.draw_in(canvas, area, Align::Right, words, size, ink);
            });
        });
    }

    fn notice(&mut self, band: &NoticeBand) {
        let scale = self.scale;
        self.canvas.fill(
            band.rect,
            seeddesk_ui::appearance::theme::with(|t| {
                t.palette.widgets.app_notepad_view_notice.argb()
            }),
        );
        self.canvas.fill(
            Rect::new(band.rect.x, band.rect.y, 3 * scale, band.rect.height),
            role_modified(),
        );
        let (canvas, fonts) = (&mut self.canvas, &self.fonts);
        canvas.clipped(band.viewport, |canvas| {
            let area = logical(band.message_rect, scale);
            let line = notice_line(fonts);
            canvas.at_scale(scale, |canvas| {
                let top = area.y + 4;
                for (row, words) in (0..).zip(notice_rows(fonts, &band.message, area.width)) {
                    fonts.text.draw_in(
                        canvas,
                        Rect::new(area.x, top + row * line, area.width, line),
                        Align::Left,
                        &words,
                        theme::text_size(),
                        theme::role_text(),
                    );
                }
            });
        });
        canvas.clipped(band.answers, |canvas| {
            for button in &band.buttons {
                let state = self.app.button_state(&button.control, true);
                canvas.at_scale(scale, |canvas| {
                    controls::button(
                        canvas,
                        &fonts.text,
                        logical(button.rect, scale),
                        button.label,
                        &controls::ButtonStyle::standard(Look::Plain),
                        state,
                    )
                });
            }
        });
        if let Some(bar) = band.scrollbar {
            bar.paint(
                self.canvas,
                seeddesk_app_widgets::scrollbar::Look::standard().scaled(self.scale),
            );
        }
    }

    fn find_bar(&mut self, band: find_bar::Placed) {
        let app = self.app;
        self.chrome(|canvas, text, _| {
            find_bar::paint(
                canvas,
                text,
                &band.bar,
                &app.find,
                &find_bar::Style::standard(),
                |part| app.button_state(&Control::Find(part), app.find.enabled(part)),
            );
        });
    }

    fn editor(&mut self) {
        let app = self.app;
        let layout = self.layout;
        let scale = self.scale;
        self.canvas.fill(layout.editor, theme::role_field());
        let Some(tab) = app.active_tab() else {
            return;
        };
        if let (Some(area), Some(page)) = (layout.page, tab.page()) {
            let margin = PAGE_MARGIN * scale;
            let found = if app.find.is_open() && app.find_on_page {
                app.find.matches()
            } else {
                &[][..]
            };
            let selected = tab.page_selected();
            let marks = crate::markdown::Marks {
                found,
                colour: find_match(),
                selected: selected
                    .as_ref()
                    .map(|range| (range, theme::field_selection())),
            };
            let inner = Rect::new(
                area.x + margin,
                area.y + margin,
                (area.width - 2 * margin).max(0),
                area.height,
            );
            let clip = area;
            let Self { canvas, fonts, .. } = self;
            canvas.clipped(clip, |canvas| {
                crate::markdown::paint(
                    page,
                    fonts,
                    canvas,
                    Rect::new(inner.x, area.y, inner.width, area.height),
                    tab.markdown_scroll.pixels() - margin,
                    marks,
                );
            });
            self.scrollbars();
            return;
        }
        self.canvas.fill(layout.gutter, bar());
        let metrics = self.fonts.metrics(layout.editor_size);
        let caret_position = tab.document.position_of(tab.document.caret());
        let selections = tab.document.selections();
        // Matches found on a rendered page stand in its words, and those found in the left side of
        // a comparison stand there, not here.
        let matches = if app.find.is_open() && !app.find_on_page && !app.find_in_reference {
            app.find.matches()
        } else {
            &[][..]
        };
        let word = tab.document.selected_word().map(str::to_owned);
        let primary = tab.document.selection();
        let syntax = tab.syntax();
        let comparison = tab.comparison.as_ref();
        // A captured patch's lines, numbered where they are code.
        let excerpt = comparison
            .and_then(|comparison| comparison.numbers.as_ref())
            .map(|numbers| numbers.right.as_slice());

        if let (Some(comparison), Some(panes)) = (comparison, layout.comparison) {
            self.left_side(tab, comparison, panes, syntax);
        }

        let plain = Inks::plain();
        let washed = comparison.map(|_| (Inks::on(came_in()), Inks::on(came_in_strong())));
        for down in 0..=layout.visible_rows() {
            let index = app.scroll_row.offset() + down;
            if index >= app.composition_row_count(tab.row_count()) {
                break;
            }
            let top = layout.text.y + i32::try_from(down).unwrap_or(0) * layout.line_height;
            if !self.repaints_row(top) {
                continue;
            }
            let baseline = top + metrics.ascent;
            let Some(source_index) = app.composition_source_row(index) else {
                if let Some(row) = app.composition_row(layout, index) {
                    let overlay = app.composition_overlay().unwrap();
                    let preedit = app.document_preedit().unwrap();
                    let source_start = overlay.display_to_source(row.source_start());
                    let source_end = overlay.display_to_source(row.source_end());
                    for (ranges, colour) in [
                        (matches, find_match()),
                        (&selections, theme::field_selection()),
                    ] {
                        let first = ranges.partition_point(|range| range.end < source_start);
                        for range in ranges[first..]
                            .iter()
                            .take_while(|range| range.start <= source_end)
                        {
                            for range in overlay.source_ranges(range.clone()) {
                                self.fill_row_rects(
                                    &row,
                                    range,
                                    layout.text,
                                    None,
                                    layout.line_height,
                                    colour,
                                );
                            }
                        }
                    }
                    if row.source_start() == 0 {
                        let number = (tab.document.position_of(overlay.display_to_source(0)).line
                            + 1)
                        .to_string();
                        self.draw_gutter_number(
                            layout.gutter,
                            baseline,
                            theme::role_text_muted(),
                            &number,
                        );
                    }
                    if preedit.cursor_begin >= 0 && preedit.cursor_end >= 0 {
                        let selection = overlay.preedit.start
                            + preedit.cursor_begin.min(preedit.cursor_end) as usize
                            ..overlay.preedit.start
                                + preedit.cursor_begin.max(preedit.cursor_end) as usize;
                        self.fill_row_rects(
                            &row,
                            selection,
                            layout.text,
                            None,
                            layout.line_height,
                            theme::field_selection(),
                        );
                    }
                    let origin = row.line_origin();
                    let end = overlay.source[origin..]
                        .find('\n')
                        .map_or(overlay.source.len(), |at| origin + at);
                    let colouring = tab.carries.borrow_mut().at(
                        &tab.document,
                        syntax,
                        tab.document
                            .position_of(overlay.display_to_source(origin))
                            .line,
                        excerpt,
                    );
                    self.draw_editor_row(
                        &row,
                        baseline,
                        colouring,
                        (&overlay.source[origin..end], origin),
                        layout.text,
                        &RowInks::all(&plain),
                    );
                    self.fill_row_rects(
                        &row,
                        overlay.preedit.clone(),
                        layout.text,
                        Some(baseline + scale * 2),
                        scale,
                        theme::role_caret(),
                    );
                }
                continue;
            };
            let row = tab.row(source_index);
            if row.filler {
                self.row_stripes(layout.gutter, layout.text, top);
                continue;
            }
            let line = tab.document.line(row.line);
            let shaped = crate::editor::row_text(app, layout, source_index);
            let mut inks = RowInks::all(&plain);

            if let Some(diff) =
                comparison.and_then(|comparison| comparison.rows().get(source_index))
            {
                if let Some((whole, strong)) = washed.as_ref().filter(|_| diff.changed) {
                    inks = RowInks {
                        row: whole,
                        strong,
                        changed: Vec::new(),
                    };
                    self.wash_row(layout.text, top, came_in());
                    if let (Some(parts), Some(shaped)) = (
                        comparison
                            .filter(|_| line.len() <= MARKED_LINE_BYTES)
                            .and_then(|comparison| {
                                comparison.changed_parts(source_index, &tab.document)
                            }),
                        shaped.as_ref(),
                    ) {
                        let start = tab.document.line_start(row.line);
                        for part in &parts.1 {
                            self.fill_row_rects(
                                shaped,
                                (start + part.start)..(start + part.end),
                                layout.text,
                                Some(top),
                                layout.line_height,
                                came_in_strong(),
                            );
                        }
                        inks.changed.clone_from(&parts.1);
                    }
                }
            }

            let physical_start = tab.document.line_start(row.line);
            let span = tab.row_bytes(row);
            let line_start = physical_start + span.start;
            let line_end = physical_start + span.end;
            if let Some(shaped) = shaped.as_ref() {
                if let Some(word) = word.as_ref().filter(|_| line.len() <= MARKED_LINE_BYTES) {
                    let colour = seeddesk_ui::appearance::theme::with(|t| {
                        t.palette.widgets.app_notepad_view_word_match.argb()
                    });
                    for found in crate::document::whole_word_matches(line, word) {
                        let range = (physical_start + found.start)..(physical_start + found.end);
                        if primary.as_ref() != Some(&range) {
                            self.fill_row_rects(
                                shaped,
                                range,
                                layout.text,
                                Some(top),
                                layout.line_height,
                                colour,
                            );
                        }
                    }
                }
                for (ranges, colour) in [
                    (matches, find_match()),
                    (&selections, theme::field_selection()),
                ] {
                    self.fill_sorted_ranges(
                        shaped,
                        ranges,
                        line_start..line_end,
                        layout.text,
                        top,
                        colour,
                    );
                }
            }

            if row.start == 0 {
                let number = comparison
                    .and_then(|view| view.numbers.as_ref())
                    .map_or(Some(row.line + 1), |numbers| {
                        numbers.right.get(row.line).copied().flatten()
                    })
                    .map(|number| number.to_string())
                    .unwrap_or_default();
                let colour = if row.line == caret_position.line {
                    theme::role_text_muted()
                } else {
                    role_faint_text()
                };
                self.draw_gutter_number(layout.gutter, baseline, colour, &number);
            }

            // Wrapped rows start partway along a line without horizontal scroll, while unwrapped
            // lines scroll sideways; continuation rows indent by the source line's leading
            // whitespace.
            if let Some(mut shaped) = shaped {
                shaped.y = top;
                let colouring =
                    tab.carries
                        .borrow_mut()
                        .at(&tab.document, syntax, row.line, excerpt);
                self.draw_editor_row(
                    &shaped,
                    baseline,
                    colouring,
                    (line, physical_start),
                    layout.text,
                    &inks,
                );

                if let Some(written) = app.link.as_ref().and_then(|link| link.written.clone()) {
                    if written.start <= line_end && written.end >= line_start {
                        let thickness = (layout.editor_size / 14).max(1);
                        self.fill_row_rects(
                            &shaped,
                            written,
                            layout.text,
                            Some(baseline + thickness * 2),
                            thickness,
                            link(),
                        );
                    }
                }
            }
        }

        if app.focused && app.modal.is_none() && !app.reference_has_focus() {
            for (index, cursor) in tab.document.cursors().into_iter().enumerate() {
                if index == 0 && app.document_preedit().is_some() {
                    continue;
                }
                let (x, y) = app.composition_source_caret(layout, cursor.caret);
                self.fill_clipped(
                    layout.text,
                    Rect::new(x, y + scale, (2 * scale).max(1), layout.line_height - scale),
                    theme::role_caret(),
                );
            }
        }
        if app.document_preedit().is_some_and(|p| p.cursor_begin >= 0) {
            if let Some((x, y)) = app.composition_caret(layout) {
                self.fill_clipped(
                    layout.text,
                    Rect::new(x, y + scale, scale, layout.line_height - scale),
                    theme::role_caret(),
                );
            }
        }
        for (line, area) in layout.expanders.clone() {
            let control = Control::Expander(line);
            let enabled = app
                .active_tab()
                .and_then(|tab| tab.diff_pages.as_ref())
                .is_some_and(|pages| !pages.busy());
            let state = self.state(&control, enabled);
            self.chrome(|canvas, _, scale| {
                let area = logical(area, scale);
                let side = area.height.min(area.width);
                let area = Rect::new(area.right() - side, area.y, side, side);
                controls::quiet_button(
                    canvas,
                    area,
                    &controls::ButtonStyle {
                        edge: controls::ButtonEdge::Flat {
                            radius: theme::role_radius(),
                        },
                        ..controls::ButtonStyle::standard(Look::Plain)
                    },
                    state,
                    |canvas, inside, ink| {
                        let mark = inside.inset(inside.height.min(inside.width) / 4);
                        seeddesk_app_drawing::icon::draw(
                            canvas,
                            mark,
                            &seeddesk_app_drawing::icon::Common::Plus,
                            ink,
                        );
                    },
                );
            });
        }
        // The divider between the two sides of a comparison, drawn after both
        // because the band that says it is in use lies over both their edges.
        if let Some(panes) = layout.comparison {
            panes
                .split
                .paint(self.canvas, app.compare_split.look(), &comparison_style());
        }
        self.scrollbars();
    }

    /// Whether any of the row at `top` falls in what this frame repaints. Ink may reach over a
    /// row's own box, so the rows either side of the damage are painted too.
    fn repaints_row(&mut self, top: i32) -> bool {
        let reach = self.canvas.reach();
        let height = self.layout.line_height;
        let repaints = top - height < reach.bottom() && top + 2 * height > reach.y;
        #[cfg(test)]
        {
            self.rows += usize::from(repaints);
        }
        repaints
    }

    fn scrollbars(&mut self) {
        let layout = self.layout;
        let scale = self.scale;
        // The shared scrollbar, drawn in the buffer's own pixels like the
        // text it scrolls, so its corners are rounded as far on every screen.
        let look = seeddesk_app_widgets::scrollbar::Look::standard().scaled(scale);
        for bar in [layout.vertical, layout.horizontal].into_iter().flatten() {
            bar.inset(scale).paint(self.canvas, look);
        }
    }

    fn fill_clipped(&mut self, clip: Rect, rect: Rect, colour: u32) {
        self.canvas
            .clipped(clip, |canvas| canvas.fill(rect, colour));
    }

    fn fill_row_rects(
        &mut self,
        row: &crate::editor::RowText,
        range: Range<usize>,
        clip: Rect,
        y: Option<i32>,
        height: i32,
        colour: u32,
    ) {
        for mut rect in row.rectangles(range, height) {
            if let Some(top) = y {
                rect.y = top;
            }
            self.fill_clipped(clip, rect, colour);
        }
    }

    /// Paint sorted source ranges on one row through one shared helper so
    /// selections and search matches never disagree on row geometry.
    fn fill_sorted_ranges(
        &mut self,
        row: &crate::editor::RowText,
        ranges: &[Range<usize>],
        shown: Range<usize>,
        clip: Rect,
        top: i32,
        colour: u32,
    ) {
        let from = ranges.partition_point(|range| range.end < shown.start);
        for range in &ranges[from..] {
            if range.start > shown.end {
                break;
            }
            self.fill_row_rects(
                row,
                range.clone(),
                clip,
                Some(top),
                self.layout.line_height,
                colour,
            );
        }
    }

    fn draw_gutter_number(&mut self, gutter: Rect, baseline: i32, colour: u32, number: &str) {
        let width = self.fonts.text_width(self.layout.editor_size, number);
        self.text_in(
            gutter,
            gutter.right() - width - 6 * self.scale,
            baseline,
            self.layout.editor_size,
            colour,
            number,
        );
    }

    fn row_stripes(&mut self, gutter: Rect, text: Rect, top: i32) {
        self.stripes(Rect::new(
            gutter.x,
            top,
            text.right() - gutter.x,
            self.layout.line_height,
        ));
    }

    fn wash_row(&mut self, area: Rect, top: i32, colour: u32) {
        let band = Rect::new(area.x, top, area.width, self.layout.line_height);
        self.fill_clipped(area, band, colour);
    }

    fn stripes(&mut self, rect: Rect) {
        let period = 8 * self.scale;
        let stripe = 2 * self.scale.max(1);
        let clip = rect.intersect(self.layout.editor);
        self.canvas.clipped(clip, |canvas| {
            // Each stripe leans one pixel along for every pixel down, so on
            // every row it starts where `x + y` is a whole number of periods.
            for y in clip.y..clip.bottom() {
                let mut x = clip.x - (clip.x + y).rem_euclid(period);
                while x < clip.right() {
                    canvas.fill(Rect::new(x, y, stripe, 1), filler_stripe());
                    x += period;
                }
            }
        });
    }

    /// The left side of a comparison: your version, read only, with the lines
    /// that went out washed red and the words on them that did stronger.
    fn left_side(
        &mut self,
        tab: &Tab,
        comparison: &crate::app::Comparison,
        panes: ComparisonPanes,
        syntax: crate::highlight::Syntax,
    ) {
        let app = self.app;
        let layout = self.layout;
        let scale = self.scale;
        let size = layout.editor_size;
        let names = comparison_names(tab);
        let matches = if app.find.is_open() && app.find_in_reference {
            app.find.matches()
        } else {
            &[][..]
        };
        self.canvas.fill(panes.left_gutter, bar());
        self.canvas.fill(panes.header, theme::role_chrome());
        self.words(
            panes.left_label,
            Align::Left,
            theme::role_text_muted(),
            names.left,
        );
        self.words(
            panes.right_label,
            Align::Left,
            theme::role_text_muted(),
            names.right,
        );
        let ascent = self.fonts.metrics(size).ascent;
        let rows = comparison.rows();
        let plain = Inks::plain();
        let (washed, strong) = (Inks::on(went_out()), Inks::on(went_out_strong()));
        for down in 0..=layout.visible_rows() {
            let index = app.scroll_row.offset() + down;
            let Some(diff) = rows.get(index) else {
                break;
            };
            let top = panes.left_text.y + i32::try_from(down).unwrap_or(0) * layout.line_height;
            if !self.repaints_row(top) {
                continue;
            }
            let baseline = top + ascent;
            let Some(line_index) = diff.left else {
                self.row_stripes(panes.left_gutter, panes.left_text, top);
                continue;
            };
            let line = comparison.left.line(line_index);
            let Some(shaped) = reference_row(app, layout, index) else {
                continue;
            };
            let mut inks = RowInks::all(&plain);
            if diff.changed {
                inks = RowInks {
                    row: &washed,
                    strong: &strong,
                    changed: Vec::new(),
                };
                self.wash_row(panes.left_text, top, went_out());
                if let Some(parts) = (line.len() <= MARKED_LINE_BYTES)
                    .then(|| comparison.changed_parts(index, &tab.document))
                    .flatten()
                {
                    let origin = comparison.left.line_start(line_index);
                    for part in &parts.0 {
                        self.fill_row_rects(
                            &shaped,
                            origin + part.start..origin + part.end,
                            panes.left_text,
                            None,
                            layout.line_height,
                            went_out_strong(),
                        );
                    }
                    inks.changed.clone_from(&parts.0);
                }
            }
            let line_start = comparison.left.line_start(line_index);
            self.fill_sorted_ranges(
                &shaped,
                matches,
                line_start..line_start + line.len(),
                panes.left_text,
                top,
                find_match(),
            );
            if let Some(selection) = comparison.left.selection() {
                self.fill_row_rects(
                    &shaped,
                    selection,
                    panes.left_text,
                    None,
                    layout.line_height,
                    theme::field_selection(),
                );
            }
            let number = comparison
                .numbers
                .as_ref()
                .map_or(Some(line_index + 1), |numbers| {
                    numbers.left.get(line_index).copied().flatten()
                })
                .map(|number| number.to_string())
                .unwrap_or_default();
            self.draw_gutter_number(panes.left_gutter, baseline, role_faint_text(), &number);
            let colouring = comparison.carries.borrow_mut().at(
                &comparison.left,
                syntax,
                line_index,
                comparison
                    .numbers
                    .as_ref()
                    .map(|numbers| numbers.left.as_slice()),
            );
            self.draw_editor_row(
                &shaped,
                baseline,
                colouring,
                (line, comparison.left.line_start(line_index)),
                panes.left_text,
                &inks,
            );
            if app.focused
                && app.modal.is_none()
                && app.reference_has_focus()
                && comparison.left.position_of(comparison.left.caret()).line == line_index
            {
                let caret = comparison.left.caret();
                let x = shaped.caret_x(caret, crate::editor::editor_affinity(app, caret));
                self.fill_clipped(
                    panes.left_text,
                    Rect::new(
                        x,
                        top + scale,
                        2 * scale,
                        (layout.line_height - scale).max(1),
                    ),
                    theme::role_caret(),
                );
            }
        }
    }
    fn draw_editor_row(
        &mut self,
        row: &crate::editor::RowText,
        baseline: i32,
        (syntax, carry): (crate::highlight::Syntax, crate::highlight::Carry),
        (line, line_start): (&str, usize),
        area: Rect,
        inks: &RowInks,
    ) {
        let size = self.layout.editor_size;
        let tokens = if syntax.is_coloured() && line.len() <= MARKED_LINE_BYTES {
            crate::highlight::line(syntax, line, carry).0
        } else {
            Vec::new()
        };
        let Self { canvas, fonts, .. } = self;
        canvas.clipped(area, |canvas| {
            fonts.draw_layout_with(
                canvas,
                row.x,
                baseline,
                size,
                &row.line,
                false,
                false,
                |glyph| {
                    let byte = row
                        .source_byte(glyph.source.start)
                        .saturating_sub(line_start);
                    let index = tokens.partition_point(|(range, _)| range.end <= byte);
                    let token = tokens
                        .get(index)
                        .filter(|(range, _)| range.start <= byte)
                        .map(|(_, token)| *token);
                    inks.at(byte).of(token)
                },
            );
        });
    }

    fn modal(&mut self, modal: &ModalLayout) {
        let Some(asked) = self.app.modal.as_ref() else {
            return;
        };
        let controls = match &modal.inner {
            PanelLayout::Name(_) => vec![Control::ModalCancel, Control::ModalAccept],
            PanelLayout::Action(confirm) => confirm.controls(Control::ActionAnswer),
            PanelLayout::Confirm(confirm) => confirm.controls(Control::ModalAnswer),
        };
        let app = self.app;
        let answers = modal_answers(asked);
        self.chrome(|canvas, text, _| {
            dialog::paint(
                canvas,
                text,
                &modal.frame,
                &modal_spec(asked, &answers),
                &dialog::DialogStyle::standard(),
                |index| {
                    controls
                        .get(index)
                        .map_or(ButtonState::Idle, |control| app.button_state(control, true))
                },
            );
        });
        if let (PanelLayout::Name(name), Modal::Name(prompt)) = (&modal.inner, asked) {
            self.field(name.field, &prompt.field.inner, true);
        }
    }
}

/// Where a field's words stand inside the box it is drawn in, in logical
/// pixels: the one answer painting it and pressing in it share.
pub fn field_area(area: Rect) -> Rect {
    area.inset_xy(seeddesk_app_widgets::controls::FIELD_TEXT_INSET, 0)
}
fn role_modified() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.app_notepad_view_modified.argb())
}
#[cfg(test)]
mod tests {
    include!("style_gallery.rs");
    use super::{
        control_at, expanded_line, layout, offset_at, paint, Control, Layout, BAR,
        EDITOR_BACKGROUND, FIND_MATCH, WORD_MATCH,
    };
    use crate::app::{App, Command, Key};
    use crate::content_colours::{
        came_in, came_in_strong, token_colour, went_out, went_out_strong,
    };
    use crate::font::Fonts;
    use crate::test_support::{
        comparing_app, count_pixels, measure, measured, named, open_file, opened_app,
        paint_frame as painted, rgba_buffer, type_text, typed, AppearanceGuard,
    };
    use seeddesk_app_drawing::canvas::Canvas;
    use seeddesk_app_drawing::geom::Rect;
    use seeddesk_app_widgets::find_bar;
    use seeddesk_app_widgets::theme;

    fn window(app: &mut App) {
        app.resized(960, 680, 1);
    }

    #[test]
    fn wrapped_fragments_show_the_same_columns_as_the_complete_expanded_line() {
        for line in [
            "ascii words and letters",
            "é漢字 words é",
            "ab\tcd\téfg\tend",
            "a\tb",
            "\twide tab",
        ] {
            let document = crate::document::Document::new(line, crate::document::LineEnding::Lf);
            let whole = expanded_line(line);
            for width in [1, 2, 3, 5, 7, 11] {
                let mut rows = crate::wrap::Rows::new();
                rows.measure(&document, Some(width));
                for index in 0..rows.count(&document) {
                    let row = rows.row(&document, index);
                    let span = rows.source_span(&document, row);
                    let fragment = super::expanded_fragment(&line[span], row.start);
                    let visible = width
                        .saturating_sub(row.indent)
                        .min(row.end.saturating_sub(row.start));
                    assert_eq!(
                        super::columns_of(&fragment, 0, visible),
                        super::columns_of(&whole, row.start, row.start + visible),
                        "line {line:?}, width {width}, row {index}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_recovered_damaged_note_has_a_visible_discard_action() {
        let (mut app, _scratch) = App::scratch("recovered-discard-button");
        let tab = app.active_tab_mut().unwrap();
        tab.record.recovered = true;
        tab.content_state = crate::app::ContentState::Damaged;
        let (_, controls) = super::content_notice(tab).unwrap();
        assert!(controls
            .iter()
            .any(|(control, label)| *control == Control::DiscardRecoveredCopy
                && *label == "Discard recovered copy"));
    }

    #[test]
    fn save_and_protection_failures_share_the_save_retry() {
        let (mut app, _scratch) = App::scratch("combined-save-failures");
        app.store.content_failure = Some("protection disk full".into());
        app.retry_protection();
        let tab = app.active_tab_mut().unwrap();
        assert!(tab.protection_failure.is_some());
        tab.save_failure = Some("file disk full".into());
        let (message, controls) = super::content_notice(tab).unwrap();
        assert!(message.contains("file disk full"));
        assert!(message.contains("protection disk full"));
        assert_eq!(controls, vec![(Control::Command(Command::Save), "Retry")]);
    }

    #[test]
    fn painting_a_late_wrapped_row_visits_only_visible_source_fragments() {
        let (mut app, _scratch) = App::scratch("paint-late-long-row");
        app.resized(600, 300, 1);
        let long = "abé\tword ".repeat(100_000);
        app.active_tab_mut()
            .unwrap()
            .document
            .replace_all(&long, crate::document::LineEnding::Lf);
        app.wrap = true;
        let mut fonts = Fonts::load().unwrap();
        let layout = layout(&mut app, &mut fonts);
        let count = app.active_tab().unwrap().row_count();
        app.scroll_row = seeddesk_app_widgets::scroll_view::ScrollView::at(
            count.saturating_sub(layout.visible_rows() + 1),
        );
        let row = app.active_tab().unwrap().row(app.scroll_row.offset());
        assert!(row.start_byte > long.len() / 2);
        let mut bytes = rgba_buffer(app.width, app.height);
        let mut canvas = Canvas::new(&mut bytes, app.width, app.height, 1);
        super::EXPANDED_BYTES.with(|bytes| bytes.set(0));
        paint(&app, &layout, &mut fonts, &mut canvas);
        let visited = super::EXPANDED_BYTES.with(|bytes| bytes.get());
        assert_eq!(
            visited, 0,
            "painting retains the measured paragraph analysis"
        );
        assert!(
            visited <= (layout.visible_rows() + 2) * (layout.visible_columns() + 8) * 4,
            "paint visited {visited} source bytes"
        );
    }

    #[test]
    fn rename_detail_wraps_inside_the_minimum_window_at_the_largest_text_size() {
        let appearance = AppearanceGuard::new();
        appearance.adopt_with(|s| {
            s.preferences.text_size = seeddesk_ui::appearance::TextSize::LARGEST;
        });
        let (mut app, _scratch) = App::scratch("rename-minimum-wrap");
        app.run_command(Command::Rename);
        let (layout, _fonts) = measure(&mut app, 420, 300, 1);
        let modal = layout.modal.as_ref().unwrap();
        assert!(modal.frame.lines.len() > 1);
        let visible = modal
            .frame
            .lines
            .iter()
            .map(|(_, text)| text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        let Some(crate::dialog::Modal::Name(prompt)) = &app.modal else {
            panic!("name prompt");
        };
        assert_eq!(visible, prompt.detail);
        for (rect, _) in &modal.frame.lines {
            assert!(rect.x >= modal.frame.panel.x && rect.right() <= modal.frame.panel.right());
            assert!(
                rect.y >= modal.frame.message.y && rect.bottom() <= modal.frame.message.bottom()
            );
        }
        assert!(modal.panel.x >= 0 && modal.panel.right() <= 420);
        assert!(modal.panel.y >= 0 && modal.panel.bottom() <= 300);
    }

    #[test]
    fn the_window_stacks_its_parts_from_the_tabs_down_to_the_status_line() {
        let (mut app, _scratch) = App::scratch("stacking");
        let layout = measured(&mut app);
        assert_eq!(layout.tabs.area.y, 0);
        assert_eq!(layout.toolbar.y, layout.tabs.area.bottom());
        assert!(layout.editor.y >= layout.toolbar.bottom());
        assert_eq!(layout.status.area.bottom(), 680);
        assert_eq!(layout.status.area.height, theme::status_height());
        assert!(layout.editor.bottom() <= layout.status.area.y);
        assert!(layout.gutter.right() <= layout.text.x);
        assert!(layout.visible_rows() > 5);
    }

    #[test]
    fn the_new_tab_button_stands_right_after_the_last_tab() {
        let (mut app, _scratch) = App::scratch("new-tab-button");
        let layout = measured(&mut app);
        let new_tab = layout.tabs.new_tab.expect("the + button");
        let last = layout.tabs.slots.last().expect("a tab");
        assert_eq!(new_tab.x, last.area.right());
        assert!(new_tab.right() <= layout.window.right());
        assert_eq!(new_tab.y, layout.tabs.area.y);
        let (x, y) = new_tab.middle();
        assert_eq!(control_at(&layout, x, y), Some(Control::NewTab));
    }

    #[test]
    fn many_tabs_shrink_instead_of_pushing_the_button_off_the_window() {
        let (mut app, _scratch) = App::scratch("many-tabs");
        for _ in 0..14 {
            app.new_local_tab();
        }
        let layout = measured(&mut app);
        assert_eq!(layout.tabs.slots.len(), app.tabs.len());
        let new_tab = layout.tabs.new_tab.expect("the + button");
        assert_eq!(new_tab.right(), layout.window.right());
        assert!(layout.tabs.slots.iter().all(|slot| slot.area.width >= 96));
        for slot in &layout.tabs.slots {
            assert!(
                slot.visible.right() <= new_tab.x,
                "a tab reached under the + button"
            );
        }
    }

    #[test]
    fn a_strip_too_full_to_show_every_tab_still_shows_the_one_in_front() {
        let (mut app, _scratch) = App::scratch("tab-scrolling");
        app.resized(480, 400, 1);
        let mut fonts = Fonts::load().expect("the embedded face is a font");
        for _ in 0..12 {
            app.new_local_tab();
        }
        let measured = layout(&mut app, &mut fonts);
        assert!(measured.tabs.offset > 0, "the strip scrolled");
        app.keep_tab_scroll(&measured);
        let slot = measured.tabs.slot(app.active).expect("the tab in front");
        let new_tab = measured.tabs.new_tab.expect("the + button");
        assert!(
            slot.area.x >= measured.tabs.area.x && slot.area.right() <= new_tab.x,
            "the tab in front is not on the strip: {slot:?}"
        );

        app.select_tab(app.active - 1);
        let beside = layout(&mut app, &mut fonts);
        assert_eq!(beside.tabs.offset, measured.tabs.offset);

        app.select_tab(0);
        let measured = layout(&mut app, &mut fonts);
        let first = measured.tabs.slots.first().expect("the first tab");
        assert_eq!(
            first.area.x, measured.tabs.area.x,
            "and so is the first one"
        );
    }

    #[test]
    fn the_pointer_finds_the_control_it_is_over() {
        let (mut app, _scratch) = App::scratch("pointer");
        let layout = measured(&mut app);
        let tab = *layout.tabs.slots.first().expect("one tab");
        let close = tab.close.expect("a close mark");
        assert_eq!(
            control_at(
                &layout,
                f64::from(tab.area.x + 4),
                f64::from(tab.area.y + 4)
            ),
            Some(Control::Tab(app.shown_tabs[0].id.clone()))
        );
        let (x, y) = close.middle();
        assert_eq!(
            control_at(&layout, x, y),
            Some(Control::CloseTab(app.shown_tabs[0].id.clone()))
        );
        let empty = layout
            .tabs
            .empty
            .expect("one short tab leaves an empty strip");
        let (x, y) = empty.middle();
        assert_eq!(control_at(&layout, x, y), Some(Control::EmptyTabStrip));
        let open = layout.tools.first().expect("a toolbar button").clone();
        assert_eq!(
            control_at(
                &layout,
                f64::from(open.rect.x + 2),
                f64::from(open.rect.y + 2)
            ),
            Some(Control::Command(Command::Open))
        );
        assert_eq!(
            control_at(
                &layout,
                f64::from(layout.text.x + 10),
                f64::from(layout.text.y + 10)
            ),
            Some(Control::Editor)
        );
    }

    #[test]
    fn a_panel_takes_every_click_and_the_scrim_puts_it_away() {
        let (mut app, _scratch) = App::scratch("panel-clicks");
        // Notepad's own panels are the ones measured here; asking *which*
        // file is File Explorer's, in its own window.
        app.run_command(Command::Rename);
        let layout = measured(&mut app);
        let modal = layout.modal.as_ref().expect("the panel was measured");
        assert_eq!(control_at(&layout, 2.0, 2.0), Some(Control::Scrim));
        assert_eq!(
            control_at(
                &layout,
                f64::from(modal.panel.x + modal.panel.width / 2),
                f64::from(modal.panel.y + 2)
            ),
            Some(Control::ModalPanel),
            "the panel's own background is not the scrim"
        );
    }

    fn marked(canvas: &Canvas, area: Rect, background: u32) -> usize {
        count_pixels(canvas, area, |pixel| pixel != background)
    }

    fn counted(canvas: &Canvas, area: Rect, colour: u32) -> usize {
        count_pixels(canvas, area, |pixel| pixel == colour)
    }

    #[test]
    fn every_band_of_the_window_is_drawn() {
        let (mut app, _scratch) = App::scratch("painting");
        window(&mut app);
        app.focused = true;
        app.new_local_tab();
        type_text(&mut app, "hello notepad");
        let mut fonts = Fonts::load().expect("the embedded face is a font");
        let (measured, mut bytes) = painted(&mut app, &mut fonts);
        let canvas = Canvas::new(&mut bytes, app.width, app.height, 1);
        assert!(
            marked(&canvas, measured.tabs.area, BAR) > 0,
            "the tab strip"
        );
        assert!(
            marked(&canvas, measured.toolbar, theme::role_chrome()) > 0,
            "the toolbar"
        );
        assert!(
            marked(&canvas, measured.gutter, BAR) > 0,
            "the line numbers"
        );
        assert!(
            marked(&canvas, measured.text, EDITOR_BACKGROUND) > 0,
            "the text itself"
        );
        assert!(
            marked(&canvas, measured.status.area, BAR) > 0,
            "the status line"
        );
        let new_tab = measured.tabs.new_tab.expect("the + button");
        assert_eq!(
            canvas.pixel(new_tab.x + new_tab.width / 2, new_tab.y + 2),
            BAR,
            "and the + button's own corner stays the strip it stands on"
        );
    }

    #[test]
    fn a_panel_dims_the_window_it_stands_over() {
        let (mut app, _scratch) = App::scratch("painting-panel");
        window(&mut app);
        app.focused = true;
        app.run_command(Command::Rename);
        let mut fonts = Fonts::load().expect("the embedded face is a font");
        let (measured, mut bytes) = painted(&mut app, &mut fonts);
        let canvas = Canvas::new(&mut bytes, app.width, app.height, 1);
        let panel = measured.modal.as_ref().expect("a panel").panel;
        assert_ne!(
            canvas.pixel(4, measured.editor.y + 4),
            EDITOR_BACKGROUND,
            "what is behind the panel is dimmed"
        );
        assert!(
            marked(&canvas, panel, theme::role_background()) > 0,
            "and the panel is drawn"
        );
    }

    #[test]
    fn a_window_squeezed_to_nothing_is_still_measured_and_painted() {
        let (mut app, _scratch) = App::scratch("painting-tiny");
        app.resized(60, 40, 1);
        app.focused = true;
        let mut fonts = Fonts::load().expect("the embedded face is a font");
        let (measured, _) = painted(&mut app, &mut fonts);
        assert!(measured.window.width == 60 && measured.window.height == 40);
        assert!(measured.editor.height > 0);

        // With no room for the search band's own controls the box shrinks
        // rather than pushing them off the window.
        app.run_command(Command::Find);
        let (measured, _) = painted(&mut app, &mut fonts);
        let band = measured.find.expect("the band was still measured");
        assert!(band.bar.query.area.right() <= band.bar.close.x);
        let close = band.device(band.bar.close);
        assert!(
            close.x >= measured.window.x && close.right() <= measured.window.right(),
            "and the one control a search always needs stays on the window"
        );
        let (x, y) = close.middle();
        assert_eq!(
            control_at(&measured, x, y),
            Some(Control::Find(find_bar::Part::Close))
        );
    }

    #[test]
    fn the_same_window_at_twice_the_scale_is_twice_as_large_in_pixels() {
        let (mut app, _scratch) = App::scratch("painting-scale");
        let (single, mut fonts) = measure(&mut app, 960, 680, 1);
        app.resized(1920, 1360, 2);
        let double = layout(&mut app, &mut fonts);
        assert_eq!(double.tabs.area.height, single.tabs.area.height * 2);
        assert!(double.advance >= single.advance * 2 - 2);
        assert_eq!(double.visible_rows(), single.visible_rows());
    }

    #[test]
    fn a_file_too_wide_for_the_window_is_given_its_scrollbars_at_once() {
        let (mut app, _scratch, path) =
            opened_app("scrollbars", "wide.txt", "x".repeat(4000).as_bytes());
        let (measured, mut fonts) = measure(&mut app, 960, 680, 1);
        let bar = measured.horizontal.expect("a horizontal scrollbar");
        assert!(bar.thumb.width < bar.track.width);
        assert_eq!(
            bar.range(),
            4000 - i64::try_from(measured.visible_columns()).expect("a window's width")
        );
        assert!(
            measured.vertical.is_none(),
            "one line needs no vertical one"
        );

        seeddesk_atomic_file::write(&path, "tall\n".repeat(400).as_bytes()).expect("a tall file");
        app.reload_active();
        app.finish_comparison_for_test();
        let measured = layout(&mut app, &mut fonts);
        assert!(measured.horizontal.is_none());
        let bar = measured.vertical.expect("a vertical scrollbar");
        assert!(bar.thumb.height < bar.track.height);
    }

    fn long_line(app: &mut App) {
        app.resized(520, 400, 1);
        type_text(
            app,
            "one two three four five six seven eight nine ten eleven twelve thirteen",
        );
    }

    #[test]
    fn a_row_carrying_on_an_indented_line_is_drawn_under_the_lines_first_word() {
        let (mut app, _scratch) = App::scratch("wrap-hanging-paint");
        app.resized(520, 400, 1);
        type_text(
            &mut app,
            "    one two three four five six seven eight nine ten eleven twelve",
        );
        app.run_command(Command::ToggleWrap);
        app.focused = true;
        let length = app.active_tab().expect("a tab").document.text().len();
        app.active_tab_mut()
            .expect("a tab")
            .document
            .select_range(0..length);
        let mut fonts = Fonts::load().expect("the embedded face is a font");
        let (measured, mut bytes) = painted(&mut app, &mut fonts);
        let canvas = Canvas::new(&mut bytes, app.width, app.height, 1);
        let tab = app.active_tab().expect("a tab");
        assert!(tab.row_count() > 1, "the line was broken to fit");
        assert_eq!(
            tab.row(1).indent,
            4,
            "and its second row hangs under \"one\""
        );
        let second = measured.text.y + measured.line_height;
        let hang = Rect::new(
            measured.text.x,
            second,
            4 * measured.advance,
            measured.line_height,
        );
        let whole = usize::try_from(hang.width * hang.height).expect("a small area");
        assert_eq!(
            counted(&canvas, hang, EDITOR_BACKGROUND),
            whole,
            "the columns the row hangs in from carry neither text nor selection"
        );
        let beside = Rect::new(hang.right(), second, 4 * measured.advance, hang.height);
        assert!(
            counted(&canvas, beside, theme::field_selection()) > 0,
            "the selection starts where the row does"
        );
        assert!(
            marked(&canvas, beside, theme::field_selection()) > 0,
            "and so does the text"
        );

        // A click in the hanging columns is a click at the start of the row,
        // and the caret it puts there is drawn where the row starts.
        let start = tab.row_start(1);
        for x in [measured.text.x, hang.right()] {
            let offset = offset_at(&app, &measured, f64::from(x) + 1.0, f64::from(second) + 1.0)
                .expect("a place in the text");
            assert_eq!(offset, start);
        }
        app.active_tab_mut()
            .expect("a tab")
            .document
            .place_caret(start, false);
        let (measured, mut bytes) = painted(&mut app, &mut fonts);
        let canvas = Canvas::new(&mut bytes, app.width, app.height, 1);
        assert_eq!(counted(&canvas, hang, EDITOR_BACKGROUND), whole);
        let mark = Rect::new(hang.right(), second, 2, measured.line_height);
        assert!(
            counted(&canvas, mark, theme::role_caret()) > 0,
            "the caret hangs with its row"
        );
    }

    #[test]
    fn the_toolbar_carries_the_wrap_toggle_and_lights_it_while_it_is_on() {
        let (mut app, _scratch) = App::scratch("wrap-toggle");
        window(&mut app);
        let mut fonts = Fonts::load().expect("the embedded face is a font");
        let measured = layout(&mut app, &mut fonts);
        let toggle = measured
            .tools
            .iter()
            .find(|button| button.command == Command::ToggleWrap)
            .expect("the toolbar offers it")
            .clone();
        assert!(!app.command_table().get(toggle.command).unwrap().checked);
        assert_eq!(
            control_at(
                &measured,
                f64::from(toggle.rect.x + 2),
                f64::from(toggle.rect.y + 2)
            ),
            Some(Control::Command(Command::ToggleWrap)),
            "and the pointer finds it"
        );

        app.run_command(Command::ToggleWrap);
        let measured = layout(&mut app, &mut fonts);
        let toggle = measured
            .tools
            .iter()
            .find(|button| button.command == Command::ToggleWrap)
            .expect("the toolbar still offers it")
            .clone();
        assert!(app.command_table().get(toggle.command).unwrap().checked);
        let (_, mut bytes) = painted(&mut app, &mut fonts);
        let canvas = Canvas::new(&mut bytes, app.width, app.height, 1);
        assert_eq!(
            canvas.pixel(toggle.rect.x + 2, toggle.rect.y + toggle.rect.height / 2),
            theme::button_primary(),
            "a toggle that is on is lit rather than drawn as a plain button"
        );
    }

    #[test]
    fn breaking_long_lines_puts_the_sideways_scrollbar_away() {
        let (mut app, _scratch, _) = opened_app(
            "wrap-scrollbars",
            "wide.txt",
            "word ".repeat(800).as_bytes(),
        );
        let (measured, mut fonts) = measure(&mut app, 960, 680, 1);
        assert!(
            measured.horizontal.is_some(),
            "one very long line runs off the side"
        );

        app.run_command(Command::ToggleWrap);
        let measured = layout(&mut app, &mut fonts);
        assert!(
            measured.horizontal.is_none(),
            "a line broken to fit never runs off the side"
        );
        let bar = measured.vertical.expect("a vertical scrollbar");
        assert!(
            bar.range() > 0,
            "the one line is drawn on more rows than fit"
        );
        assert_eq!(
            app.scroll_column.offset(),
            0,
            "and there is nowhere sideways to go"
        );
    }

    #[test]
    fn a_click_below_a_broken_line_lands_further_along_that_same_line() {
        let (mut app, _scratch) = App::scratch("wrap-clicks");
        long_line(&mut app);
        app.run_command(Command::ToggleWrap);
        let mut fonts = Fonts::load().expect("the embedded face is a font");
        let measured = layout(&mut app, &mut fonts);
        let tab = app.active_tab().expect("a tab");
        assert!(tab.row_count() > 1, "the line was broken to fit");
        assert_eq!(tab.row(1).line, 0, "and its second row is the same line");
        let start_of_second = tab.row_start(1);

        let offset = offset_at(
            &app,
            &measured,
            f64::from(measured.text.x) + 1.0,
            f64::from(measured.text.y + measured.line_height) + 1.0,
        )
        .expect("a place in the text");
        assert_eq!(offset, start_of_second);
        assert_eq!(
            app.active_tab()
                .expect("a tab")
                .document
                .position_of(offset)
                .line,
            0,
            "one line of text, however many rows it took"
        );
    }

    #[test]
    fn a_line_broken_to_fit_is_drawn_on_every_row_it_needs_and_numbered_once() {
        let (mut app, _scratch) = App::scratch("wrap-painting");
        long_line(&mut app);
        app.run_command(Command::ToggleWrap);
        let mut fonts = Fonts::load().expect("the embedded face is a font");
        let (measured, mut bytes) = painted(&mut app, &mut fonts);
        let canvas = Canvas::new(&mut bytes, app.width, app.height, 1);
        let band = |area: Rect, row: i32| {
            Rect::new(
                area.x,
                area.y + row * measured.line_height,
                area.width,
                measured.line_height,
            )
        };
        assert!(marked(&canvas, band(measured.text, 0), EDITOR_BACKGROUND) > 0);
        assert!(
            marked(&canvas, band(measured.text, 1), EDITOR_BACKGROUND) > 0,
            "the rest of the line is drawn underneath it"
        );
        assert!(
            marked(&canvas, band(measured.gutter, 0), BAR) > 0,
            "the line carries its number"
        );
        assert_eq!(
            marked(&canvas, band(measured.gutter, 1), BAR),
            0,
            "and carries it only once, however many rows it took"
        );
    }

    #[test]
    fn the_search_band_stands_over_the_text_and_the_pointer_finds_its_controls() {
        let (mut app, _scratch) = App::scratch("find-band");
        window(&mut app);
        let mut fonts = Fonts::load().expect("the embedded face is a font");
        let without = layout(&mut app, &mut fonts);
        assert!(
            without.find.is_none(),
            "there is no band until a search is asked for"
        );

        app.run_command(Command::Find);
        let measured = layout(&mut app, &mut fonts);
        let band = measured.find.expect("the band was measured");
        assert!(band.area.y >= measured.toolbar.bottom());
        assert_eq!(
            measured.editor.y,
            band.area.bottom(),
            "and the text starts underneath it"
        );
        assert!(
            measured.visible_rows() < without.visible_rows(),
            "the band took its room from the text"
        );
        assert!(
            band.bar.query.area.right() <= band.bar.readout.x,
            "the box stops before the readout beside it"
        );
        assert!(
            band.bar.match_case.is_some() && band.bar.whole_word.is_some(),
            "an editor offers both stricter ways of matching"
        );

        for (part, rect) in band.bar.parts() {
            let (x, y) = band.device(rect).middle();
            assert_eq!(
                control_at(&measured, x, y),
                Some(Control::Find(part)),
                "the pointer finds {part:?}"
            );
        }
        assert_eq!(
            control_at(
                &measured,
                f64::from(band.area.x + 1),
                f64::from(band.area.y + 1)
            ),
            Some(Control::Find(find_bar::Part::Band)),
            "and the band's own background is not the text under it"
        );
    }

    #[test]
    fn every_place_the_search_found_is_washed_over_in_the_text() {
        let (mut app, _scratch) = App::scratch("find-painting");
        window(&mut app);
        app.focused = true;
        let mut fonts = Fonts::load().expect("the embedded face is a font");
        type_text(&mut app, "alpha beta alpha");
        app.key(&named(Key::Home));
        app.run_command(Command::Find);
        type_text(&mut app, "alpha");

        let (measured, mut bytes) = painted(&mut app, &mut fonts);
        let canvas = Canvas::new(&mut bytes, app.width, app.height, 1);
        let col = |from: i32, to: i32| columns(&measured, 0, from, to);
        assert!(
            counted(&canvas, col(0, 5), theme::field_selection()) > 0,
            "the first"
        );
        assert_eq!(counted(&canvas, col(0, 5), FIND_MATCH), 0);
        assert!(counted(&canvas, col(11, 16), FIND_MATCH) > 0, "the second");
        assert_eq!(counted(&canvas, col(6, 10), FIND_MATCH), 0, "not \"beta\"");
        assert_eq!(
            counted(&canvas, col(6, 10), theme::field_selection()),
            0,
            "nor is it selected"
        );
    }

    #[test]
    fn a_long_status_message_is_cut_short_of_the_note_beside_it() {
        let (mut app, _scratch) = App::scratch("status-room");
        window(&mut app);
        app.report_trouble("cannot save ".to_owned() + &"a-very-long-name/".repeat(12));
        let mut fonts = Fonts::load().expect("the embedded face is a font");
        let (measured, mut bytes) = painted(&mut app, &mut fonts);
        let status = &measured.status;
        let style = status.style();
        assert!(!status.detail.is_empty(), "the note says something");
        assert!(!status.message.is_empty(), "and so does the message");
        assert_eq!(
            status.message.right() + style.gap,
            status.detail.x,
            "the line's own gap stands between them"
        );
        let gap = Rect::new(
            status.message.right(),
            status.area.y + style.rule,
            style.gap,
            status.area.height - style.rule,
        );
        let canvas = Canvas::new(&mut bytes, app.width, app.height, 1);
        assert_eq!(
            counted(&canvas, gap, BAR),
            usize::try_from(gap.width * gap.height).expect("a small gap"),
            "the message stopped short of the note rather than running into it"
        );
    }

    #[test]
    fn tabs_expand_to_their_stops_when_a_line_is_drawn() {
        assert_eq!(expanded_line("a\tb"), "a   b");
        assert_eq!(expanded_line("\tx"), "    x");
        assert_eq!(expanded_line("abcd\te"), "abcd    e");
        assert_eq!(expanded_line("plain"), "plain");
    }

    fn opened(name: &str, file: &str, text: &str) -> (App, crate::app::ScratchStore) {
        let (mut app, scratch) = App::scratch(name);
        window(&mut app);
        app.focused = true;
        open_file(&mut app, &scratch, file, text);
        (app, scratch)
    }

    fn columns(measured: &Layout, row: i32, from: i32, to: i32) -> Rect {
        Rect::new(
            measured.text.x + from * measured.advance,
            measured.text.y + row * measured.line_height,
            (to - from) * measured.advance,
            measured.line_height,
        )
    }

    #[test]
    fn a_json_file_is_drawn_in_the_colours_of_its_parts() {
        use crate::highlight::Token;
        let (mut app, _scratch) = opened("json-colours", "data.json", "{\"key\": 42, \"s\": true}");
        let mut fonts = Fonts::load().expect("the embedded face is a font");
        let (measured, mut bytes) = painted(&mut app, &mut fonts);
        let canvas = Canvas::new(&mut bytes, app.width, app.height, 1);
        assert!(
            counted(
                &canvas,
                columns(&measured, 0, 1, 6),
                token_colour(Token::Key)
            ) > 0,
            "the key"
        );
        assert!(
            counted(
                &canvas,
                columns(&measured, 0, 8, 10),
                token_colour(Token::Number)
            ) > 0,
            "the number"
        );
        assert!(
            counted(
                &canvas,
                columns(&measured, 0, 17, 21),
                token_colour(Token::Literal)
            ) > 0,
            "true"
        );
        assert_eq!(
            counted(
                &canvas,
                columns(&measured, 0, 8, 10),
                token_colour(Token::Key)
            ),
            0
        );

        let (mut plain, _scratch) = opened("json-plain", "data.txt", "{\"key\": 42}");
        let (measured, mut bytes) = painted(&mut plain, &mut fonts);
        let canvas = Canvas::new(&mut bytes, plain.width, plain.height, 1);
        assert_eq!(
            counted(
                &canvas,
                columns(&measured, 0, 1, 6),
                token_colour(Token::Key)
            ),
            0,
            "a plain text file is not coloured"
        );
    }

    #[test]
    fn rust_and_python_files_are_drawn_in_the_colours_of_their_parts() {
        use crate::highlight::Token;
        let mut fonts = Fonts::load().expect("the embedded face is a font");
        let (mut app, _scratch) = opened("rust-colours", "main.rs", "fn main() {}");
        let (measured, mut bytes) = painted(&mut app, &mut fonts);
        let canvas = Canvas::new(&mut bytes, app.width, app.height, 1);
        assert!(
            counted(
                &canvas,
                columns(&measured, 0, 0, 2),
                token_colour(Token::Keyword)
            ) > 0,
            "fn"
        );
        assert!(
            counted(
                &canvas,
                columns(&measured, 0, 3, 7),
                token_colour(Token::Function)
            ) > 0,
            "main"
        );

        let text = "def f():\n    \"\"\"Doc\n    while\n    \"\"\"\n    return 1\n";
        let (mut app, _scratch) = opened("python-colours", "tool.py", text);
        let (measured, mut bytes) = painted(&mut app, &mut fonts);
        let canvas = Canvas::new(&mut bytes, app.width, app.height, 1);
        let while_word = columns(&measured, 2, 4, 9);
        assert!(
            counted(&canvas, while_word, token_colour(Token::String)) > 0,
            "a word inside the docstring is part of it"
        );
        assert_eq!(
            counted(&canvas, while_word, token_colour(Token::Keyword)),
            0
        );
        assert!(
            counted(
                &canvas,
                columns(&measured, 4, 4, 10),
                token_colour(Token::Keyword)
            ) > 0,
            "return, after the docstring closed"
        );

        // Commenting out the line that opened the docstring leaves the word
        // below it out of any string.
        let tab = app.active_tab_mut().expect("a tab");
        let start = tab.document.line_start(1);
        tab.document.place_caret(start, false);
        app.key(&typed("#"));
        let (measured, mut bytes) = painted(&mut app, &mut fonts);
        let canvas = Canvas::new(&mut bytes, app.width, app.height, 1);
        let while_word = columns(&measured, 2, 4, 9);
        assert!(counted(&canvas, while_word, token_colour(Token::Keyword)) > 0);
        assert_eq!(counted(&canvas, while_word, token_colour(Token::String)), 0);
    }

    #[test]
    fn a_captured_patch_draws_its_metadata_and_hunk_headers_plain() {
        use crate::highlight::Token;
        let mut app = App::start(crate::store::Store::unkept()).unwrap();
        window(&mut app);
        app.focused = true;
        app.open_item(crate::app::snapshot::Item::Comparison(crate::app::snapshot::Request {
            path: "src/main.rs".into(),
            against: "Against main".into(),
            diff: "index 1234567..89abcde 100644\n--- a/src/main.rs\n+++ b/src/main.rs\n@@ -1 +1 @@ fn main() {\n-fn old() {}\n+fn new() {}\n".into(),
        }))
        .expect("the patch opens");
        let mut fonts = Fonts::load().expect("the embedded face is a font");
        let (measured, mut bytes) = painted(&mut app, &mut fonts);
        let canvas = Canvas::new(&mut bytes, app.width, app.height, 1);
        let left = measured.comparison.as_ref().expect("two sides").left_text;
        let left_columns = |row: i32, from: i32, to: i32| {
            Rect::new(
                left.x + from * measured.advance,
                left.y + row * measured.line_height,
                (to - from) * measured.advance,
                measured.line_height,
            )
        };
        let keyword = token_colour(Token::Keyword);
        assert_eq!(
            counted(
                &canvas,
                columns(&measured, 0, 23, 29),
                token_colour(Token::Number)
            ),
            0,
            "the mode on the index line is no number"
        );
        assert_eq!(
            counted(&canvas, columns(&measured, 3, 12, 14), keyword),
            0,
            "the fn in a hunk header"
        );
        assert_eq!(counted(&canvas, left_columns(3, 12, 14), keyword), 0);
        assert!(
            counted(&canvas, columns(&measured, 4, 0, 2), keyword) > 0,
            "the code that came in"
        );
        assert!(
            counted(&canvas, left_columns(4, 0, 2), keyword) > 0,
            "the code that went out"
        );
    }

    #[test]
    fn a_json_line_too_long_to_colour_in_good_time_is_drawn_plain() {
        use crate::highlight::Token;
        let long = format!("{{\"key\": \"{}\"}}", "x".repeat(super::MARKED_LINE_BYTES));
        let (mut app, _scratch) = opened("json-long", "minified.json", &long);
        let mut fonts = Fonts::load().expect("the embedded face is a font");
        painted(&mut app, &mut fonts);
        assert!(
            fonts.paint_pending(),
            "the oversized row queues viewport preparation"
        );
        fonts.finish_paint();
        let (measured, mut bytes) = painted(&mut app, &mut fonts);
        let canvas = Canvas::new(&mut bytes, app.width, app.height, 1);
        assert_eq!(
            counted(
                &canvas,
                columns(&measured, 0, 1, 6),
                token_colour(Token::Key)
            ),
            0
        );
        assert!(
            marked(&canvas, columns(&measured, 0, 1, 6), EDITOR_BACKGROUND) > 0,
            "but it is still drawn"
        );
    }

    #[test]
    fn a_selected_word_marks_the_other_places_it_stands() {
        let (mut app, _scratch) = opened("word-marks", "words.txt", "alpha beta alpha alphabet");
        app.active_tab_mut()
            .expect("a tab")
            .document
            .select_range(0..5);
        let mut fonts = Fonts::load().expect("the embedded face is a font");
        let (measured, mut bytes) = painted(&mut app, &mut fonts);
        let canvas = Canvas::new(&mut bytes, app.width, app.height, 1);
        assert!(
            counted(&canvas, columns(&measured, 0, 11, 16), WORD_MATCH) > 0,
            "the other alpha"
        );
        assert_eq!(
            counted(&canvas, columns(&measured, 0, 0, 5), WORD_MATCH),
            0,
            "not the selected one"
        );
        assert_eq!(
            counted(&canvas, columns(&measured, 0, 17, 25), WORD_MATCH),
            0,
            "not alphabet"
        );
        assert_eq!(
            counted(&canvas, columns(&measured, 0, 6, 10), WORD_MATCH),
            0,
            "not beta"
        );

        app.active_tab_mut()
            .expect("a tab")
            .document
            .select_range(0..3);
        let (measured, mut bytes) = painted(&mut app, &mut fonts);
        let canvas = Canvas::new(&mut bytes, app.width, app.height, 1);
        assert_eq!(
            counted(&canvas, columns(&measured, 0, 11, 16), WORD_MATCH),
            0,
            "part of a word marks nothing"
        );
    }

    #[test]
    fn every_caret_is_drawn() {
        let (mut app, _scratch) = opened("carets", "c.txt", "one\ntwo\nthree");
        app.active_tab_mut()
            .expect("a tab")
            .document
            .place_caret(0, false);
        app.active_tab_mut()
            .expect("a tab")
            .document
            .toggle_caret(4);
        app.active_tab_mut()
            .expect("a tab")
            .document
            .toggle_caret(8);
        let mut fonts = Fonts::load().expect("the embedded face is a font");
        let (measured, mut bytes) = painted(&mut app, &mut fonts);
        let canvas = Canvas::new(&mut bytes, app.width, app.height, 1);
        for row in 0..3 {
            let mark = Rect::new(
                measured.text.x,
                measured.text.y + row * measured.line_height,
                2,
                measured.line_height,
            );
            assert!(
                counted(&canvas, mark, theme::role_caret()) > 0,
                "a caret on row {row}"
            );
        }
    }

    #[test]
    fn a_comparison_marks_what_went_out_on_the_left_and_what_came_in_on_the_right() {
        let (mut app, _scratch, _) = comparing_app(
            "comparison-paint",
            "c.txt",
            "same\nold value\n",
            "same\nnew value\nadded\n",
        );
        window(&mut app);
        app.focused = true;
        let mut fonts = Fonts::load().expect("the embedded face is a font");
        let (measured, mut bytes) = painted(&mut app, &mut fonts);
        let canvas = Canvas::new(&mut bytes, app.width, app.height, 1);
        let panes = measured.comparison.expect("two sides");
        assert!(
            panes.left_text.right() <= measured.gutter.x,
            "yours stands on the left"
        );
        let row = |area: Rect, index: i32| {
            Rect::new(
                area.x,
                area.y + index * measured.line_height,
                area.width,
                measured.line_height,
            )
        };
        assert!(counted(&canvas, row(panes.left_text, 1), went_out()) > 0);
        assert!(
            counted(&canvas, row(panes.left_text, 1), went_out_strong()) > 0,
            "\"old\" went out"
        );
        assert!(counted(&canvas, row(measured.text, 1), came_in()) > 0);
        assert!(
            counted(&canvas, row(measured.text, 1), came_in_strong()) > 0,
            "\"new\" came in"
        );
        assert!(
            counted(&canvas, row(measured.text, 2), came_in()) > 0,
            "a whole line came in"
        );
        assert_eq!(
            counted(&canvas, row(panes.left_text, 0), went_out()),
            0,
            "the same line is not marked"
        );
        assert_eq!(counted(&canvas, row(measured.text, 0), came_in()), 0);
    }

    #[test]
    fn the_markdown_checkbox_stands_on_the_toolbar_and_the_page_is_drawn() {
        let (mut app, _scratch) = opened(
            "markdown-paint",
            "notes.md",
            "# Big title\n\nA paragraph of words.\n\n```\ncode\n```\n",
        );
        let mut fonts = Fonts::load().expect("the embedded face is a font");
        let narrow = layout(&mut app, &mut fonts);
        let bar = app.command_table().toolbar(
            super::command_toolbar_area(narrow.toolbar, narrow.caret_readout, app.scale),
            &fonts.toolbar,
        );
        assert!(bar.overflow.contains(&Command::RenderMarkdown));
        assert!(bar.more.is_some(), "Markdown stays available in More");
        app.resized(1200, 680, 1);
        let measured = layout(&mut app, &mut fonts);
        let checkbox = measured
            .tools
            .iter()
            .find(|button| button.command == Command::RenderMarkdown)
            .expect("a Markdown file is offered its rendering")
            .clone();
        assert!(!app.command_table().get(checkbox.command).unwrap().checked);
        assert_eq!(
            control_at(
                &measured,
                f64::from(checkbox.rect.x + 4),
                f64::from(checkbox.rect.y + 4)
            ),
            Some(Control::Command(Command::RenderMarkdown))
        );
        app.run_command(Command::RenderMarkdown);
        let (measured, mut bytes) = painted(&mut app, &mut fonts);
        let canvas = Canvas::new(&mut bytes, app.width, app.height, 1);
        let page = measured.page.expect("the page");
        assert!(
            marked(&canvas, page, EDITOR_BACKGROUND) > 0,
            "the page has something on it"
        );
        let checkbox = measured
            .tools
            .iter()
            .find(|button| button.command == Command::RenderMarkdown)
            .expect("still offered")
            .clone();
        assert!(app.command_table().get(checkbox.command).unwrap().checked);
        assert!(
            counted(&canvas, checkbox.rect, theme::button_primary()) > 0,
            "and its box is ticked"
        );
    }

    fn adopt_theme(guard: &AppearanceGuard, name: &str, high_contrast: bool) {
        guard.adopt_with(|snapshot| {
            snapshot.theme = None;
            snapshot.preferences.theme =
                seeddesk_ui::appearance::theme::ThemeName::new(name).expect("a theme's name");
            snapshot.preferences.high_contrast = high_contrast;
        });
    }

    /// A light theme draws a comparison and a rendered page in its own washes
    /// and inks, and a page laid out before the theme changed follows it.
    #[test]
    fn a_light_theme_draws_comparisons_and_rendered_pages_in_light_colours() {
        use crate::content_colours::{code_box, quote_bar, rule, table_head};
        let guard = AppearanceGuard::new();
        let mut fonts = Fonts::load().expect("the embedded face is a font");
        let source = "// Adds one.\nfn add(value: u32) -> u32 {\n    let text = \"old\"; // was\n    value + 1\n}\n";
        let (mut compared, _compared, _) = comparing_app(
            "light-comparison",
            "add.rs",
            source,
            &source
                .replace("\"old\"; // was", "\"new\"; // is now")
                .replace("}\n", "}\n\n#[test]\nfn added() {}\n"),
        );
        window(&mut compared);
        let (mut page, _page) = opened(
            "light-page",
            "page.md",
            "# Title\n\nText with `code` and [a link](https://example.org).\n\n> Quoted\n\n| Key | `Head` |\n|:--|--:|\n| a | [b](https://example.org) |\n\n```rust\n// A comment\nfn main() { let name = \"text\"; }\n```\n\n---\n",
        );
        window(&mut page);
        page.run_command(Command::RenderMarkdown);

        for (theme, high_contrast) in [("original", false), ("paper", false), ("paper", true)] {
            adopt_theme(&guard, theme, high_contrast);
            let fill = |colour| {
                seeddesk_ui::appearance::presented_argb(colour, seeddesk_ui::appearance::Ink::Fill)
            };
            let edge = |colour| {
                seeddesk_ui::appearance::presented_argb(colour, seeddesk_ui::appearance::Ink::Edge)
            };
            let (measured, mut bytes) = painted(&mut compared, &mut fonts);
            let canvas = Canvas::new(&mut bytes, compared.width, compared.height, 1);
            let left = measured.comparison.expect("two sides").left_text;
            for (area, colour) in [
                (left, went_out()),
                (left, went_out_strong()),
                (measured.text, came_in()),
                (measured.text, came_in_strong()),
            ] {
                assert!(counted(&canvas, area, fill(colour)) > 0, "{theme}");
            }
            let (measured, mut bytes) = painted(&mut page, &mut fonts);
            let canvas = Canvas::new(&mut bytes, page.width, page.height, 1);
            let area = measured.page.expect("the page");
            for colour in [
                fill(code_box()),
                fill(table_head()),
                edge(quote_bar()),
                edge(rule()),
            ] {
                assert!(counted(&canvas, area, colour) > 0, "{theme}: {colour:08x}");
            }
        }
    }

    fn hued(canvas: &Canvas, area: Rect, hue: impl Fn(u8, u8, u8) -> bool) -> usize {
        count_pixels(canvas, area, |pixel| {
            let [blue, green, red, _] = pixel.to_le_bytes();
            hue(red, green, blue)
        })
    }

    /// Verifies color emoji preserve their RGB hues in source and in plain, bold, and italic
    /// rendered Markdown.
    #[test]
    fn emoji_keep_their_own_colours_in_source_and_rendered_markdown() {
        let green =
            |r: u8, g: u8, b: u8| g > 120 && g > r.saturating_add(40) && g > b.saturating_add(40);
        let red = |r: u8, g: u8, b: u8| r > 180 && g < 110 && b < 110;
        let yellow = |r: u8, g: u8, b: u8| r > 180 && g > 150 && b < 90;
        let check = |canvas: &Canvas, area: Rect, what: &str| {
            for (name, hue) in [
                ("green", &green as &dyn Fn(u8, u8, u8) -> bool),
                ("red", &red),
                ("yellow", &yellow),
            ] {
                assert!(
                    hued(canvas, area, hue) >= 12,
                    "{what}: the {name} light is drawn in its colour"
                );
            }
        };
        for line in [
            "🟢 good 🟡 fair 🔴 poor ⚪ 🔵 🐛",
            "**🟢 good 🟡 fair 🔴 poor**",
            "*🟢 good 🟡 fair 🔴 poor*",
        ] {
            let (mut app, _scratch) =
                opened("emoji-colour", "audit.md", &format!("# Audit\n\n{line}\n"));
            let mut fonts = Fonts::load().expect("the embedded face is a font");
            let (measured, mut bytes) = painted(&mut app, &mut fonts);
            let canvas = Canvas::new(&mut bytes, app.width, app.height, 1);
            check(&canvas, measured.text, &format!("source {line:?}"));
            app.run_command(Command::RenderMarkdown);
            let (measured, mut bytes) = painted(&mut app, &mut fonts);
            let canvas = Canvas::new(&mut bytes, app.width, app.height, 1);
            let page = measured.page.expect("the page");
            check(&canvas, page, &format!("rendered {line:?}"));
        }
    }

    /// Paint a few windows for a person to look at: rendered Markdown, JSON,
    /// a file changed on disk and its comparison, several carets. Each goes
    /// through `painted`, so it is kept as a PNG when a directory is named for
    /// pictures. Run by hand, as the test reads the wall clock:
    ///
    /// ```sh
    /// SEEDDESK_APP_FRAME_DIR=.artifacts/frames/notepad ./scripts/cargo.sh \
    ///     --manifest-path "$PWD/apps/notepad/Cargo.toml" --target-dir "$PWD/apps/notepad/target" \
    ///     test --release --locked --bin notepad snapshots -- --ignored
    /// ```
    #[test]
    #[ignore = "paints pictures for a person to look at"]
    fn snapshots_for_a_person_to_look_at() {
        let mut fonts = Fonts::load().expect("the embedded face is a font");
        let save = |app: &mut App, fonts: &mut Fonts, name: &str| {
            let (_, bytes) = painted(app, fonts);
            assert!(bytes.iter().any(|byte| *byte != 0), "{name} drew itself");
        };
        let markdown = "# Notepad\n\nA text editor with **tabs**, *emphasis*, `code` and [links](https://example.org).\n\n## Lists\n\n- first item\n- second item with a much longer text that has to wrap around onto the next line of the page\n  - nested item\n1. numbered\n2. again\n- [x] done task\n- [ ] open task\n\n> A quoted remark that says something\n> over two lines.\n\n```json\n{\"name\": \"Notepad\", \"tabs\": 3, \"wrap\": false}\n```\n\n---\n\n| Key | Meaning | Count |\n|:----|:-------:|------:|\n| a | first | 1 |\n| b | ~~second~~ | 22 |\n";
        let (mut app, _scratch) = opened("snap-md", "README.md", markdown);
        save(&mut app, &mut fonts, "markdown-source");
        app.run_command(Command::RenderMarkdown);
        save(&mut app, &mut fonts, "markdown-rendered");

        let json = "{\n  \"name\": \"Notepad\",\n  \"version\": 1.5,\n  \"tags\": [\"text\", \"editor\"],\n  \"enabled\": true,\n  \"parent\": null // a comment\n}\n";
        let (mut app, _scratch) = opened("snap-json", "package.json", json);
        app.active_tab_mut()
            .expect("a tab")
            .document
            .select_range(5..9);
        save(&mut app, &mut fonts, "json");

        let (mut app, scratch) = opened(
            "snap-diff",
            "compare.txt",
            "fn main() {\n    let answer = 41;\n    println!(\"{answer}\");\n    old_call();\n}\n",
        );
        seeddesk_atomic_file::write(scratch.path("compare.txt"), "fn main() {\n    let answer = 42;\n    println!(\"{answer}\");\n    new_call();\n    another();\n}\n").expect("changed");
        let mut clock = std::time::Instant::now();
        clock += std::time::Duration::from_secs(2);
        app.tick(clock);
        save(&mut app, &mut fonts, "changed-band");
        app.show_differences();
        save(&mut app, &mut fonts, "comparison");

        let (mut app, _scratch) = opened("snap-carets", "c.txt", "alpha\nbeta\ngamma\ndelta\n");
        {
            let document = &mut app.active_tab_mut().expect("a tab").document;
            document.place_caret(2, false);
            document.toggle_caret(8);
            document.toggle_caret(13);
        }
        save(&mut app, &mut fonts, "carets");
    }
}

#[cfg(test)]
mod divider {
    use seeddesk_app_drawing::canvas::Canvas;
    use seeddesk_app_drawing::geom::Rect;
    use seeddesk_app_widgets::split_pane::{Look, Memory};
    use seeddesk_app_widgets::theme;
    use seeddesk_app_window::shell::{PointerEventKind, BTN_LEFT};

    use super::{comparison_sizes, comparison_style, layout, Layout};
    use crate::app::{App, Key, ScratchStore};
    use crate::font::Fonts;
    use crate::test_support::{comparing_app, paint_measured as painted};

    fn comparing(name: &str, scale: i32) -> (App, ScratchStore, Fonts) {
        let (mut app, scratch, _) = comparing_app(
            name,
            "c.txt",
            "same\nold value\n",
            "same\nnew value\nadded\n",
        );
        app.resized(960 * scale, 680 * scale, scale);
        let fonts = Fonts::load().expect("the embedded face is a font");
        (app, scratch, fonts)
    }

    fn press(time: u32) -> PointerEventKind {
        PointerEventKind::Press {
            time,
            button: BTN_LEFT,
            serial: 1,
        }
    }

    fn motion() -> PointerEventKind {
        PointerEventKind::Motion { time: 0 }
    }

    fn release() -> PointerEventKind {
        PointerEventKind::Release {
            time: 0,
            button: BTN_LEFT,
            serial: 2,
        }
    }

    /// The middle of `area`, which is in buffer pixels, as the logical point
    /// the pointer names at `scale`.
    fn centre(area: Rect, scale: i32) -> (f64, f64) {
        let scale = f64::from(scale);
        (
            f64::from(area.centre_x()) / scale,
            f64::from(area.centre_y()) / scale,
        )
    }

    fn drag(app: &mut App, measured: &Layout, from: (f64, f64), to: (f64, f64), time: u32) {
        assert!(
            app.divider_pointer(measured, from, &press(time)).taken,
            "the grip"
        );
        assert!(app.divider_pointer(measured, to, &motion()).taken);
        assert!(app.divider_pointer(measured, to, &release()).taken);
    }

    #[test]
    fn the_two_sides_are_as_wide_as_their_divider_says() {
        let (mut app, _scratch, mut fonts) = comparing("divider-drag", 1);
        let before = layout(&mut app, &mut fonts);
        let panes = before.comparison.expect("two sides");
        let split = panes.split;
        assert_eq!(split.divider.width, 2, "two pixels, as the line always was");
        assert_eq!(split.divider.x, panes.left_text.right());
        assert_eq!(before.gutter.x, split.divider.right());
        assert_eq!(split.divider.y, panes.header.y);
        assert_eq!(split.divider.bottom(), before.editor.bottom());

        let (x, y) = centre(split.grip, 1);
        drag(&mut app, &before, (x, y), (x - 100.0, y), 0);
        let after = layout(&mut app, &mut fonts);
        let moved = after.comparison.expect("two sides");
        assert_eq!(moved.split.first.width, split.first.width - 100);
        assert_eq!(
            after.gutter.x,
            before.gutter.x - 100,
            "the file has the room"
        );
        assert_eq!(moved.left_text.right(), moved.split.divider.x);

        let (x, y) = centre(moved.split.grip, 1);
        drag(&mut app, &after, (x, y), (-5000.0, y), 1000);
        let narrowest = layout(&mut app, &mut fonts);
        let narrowest = narrowest.comparison.expect("two sides").split;
        assert_eq!(narrowest.first.width, comparison_sizes().least);
        let (x, y) = centre(narrowest.grip, 1);
        let measured = layout(&mut app, &mut fonts);
        drag(&mut app, &measured, (x, y), (5000.0, y), 2000);
        let widest = layout(&mut app, &mut fonts);
        assert_eq!(
            widest.comparison.expect("two sides").split.second.width,
            comparison_sizes().other_least
        );
    }

    /// At 2x scale, the divider is laid out in buffer pixels while pointer input and its saved
    /// position remain in logical pixels.
    #[test]
    fn on_a_dense_screen_the_divider_is_laid_out_and_moved_in_buffer_pixels() {
        let (mut app, _scratch, mut fonts) = comparing("divider-scaled", 2);
        let before = layout(&mut app, &mut fonts);
        let split = before.comparison.expect("two sides").split;
        assert_eq!(
            split.divider.width, 4,
            "two logical pixels at twice the scale"
        );
        let (x, y) = centre(split.grip, 2);
        drag(&mut app, &before, (x, y), (x - 50.0, y), 0);
        let after = layout(&mut app, &mut fonts);
        let after = after.comparison.expect("two sides").split;
        assert_eq!(after.first.width, split.first.width - 100);
        assert_eq!(app.compare_split.chosen(), Some(after.first.width / 2));
    }

    #[test]
    fn f8_hands_the_divider_the_keys_and_it_is_drawn_lit_while_it_has_them() {
        let (mut app, _scratch, mut fonts) = comparing("divider-keys", 1);
        let measured = layout(&mut app, &mut fonts);
        let split = measured.comparison.expect("two sides").split;
        let mut idle = painted(&app, &measured, &mut fonts);
        let middle = split.divider.centre_y();
        assert_eq!(
            Canvas::new(&mut idle, app.width, app.height, 1).pixel(split.divider.x, middle),
            theme::role_divider()
        );

        assert!(!app.divider_key(&measured, Key::Left, false), "no keys yet");
        assert!(app.divider_key(&measured, Key::F8, false));
        assert_eq!(app.compare_split.look(), Look::Focused);
        assert!(app.divider_key(&measured, Key::Left, false));
        let moved = layout(&mut app, &mut fonts);
        let narrower = moved.comparison.expect("two sides").split;
        assert!(narrower.first.width < split.first.width);
        let mut lit = painted(&app, &moved, &mut fonts);
        assert_eq!(
            Canvas::new(&mut lit, app.width, app.height, 1).pixel(narrower.divider.x, middle),
            comparison_style().focused
        );

        assert!(app.divider_key(&moved, Key::Escape, false));
        assert!(!app.compare_split.has_keys());
        assert_eq!(app.compare_split.chosen(), None, "back where it was");
    }

    #[test]
    fn without_a_comparison_there_is_no_divider() {
        let (mut app, _scratch) = App::scratch("divider-none");
        app.resized(960, 680, 1);
        let mut fonts = Fonts::load().expect("the embedded face is a font");
        let measured = layout(&mut app, &mut fonts);
        assert!(measured.comparison.is_none());
        let (x, y) = centre(measured.text, 1);
        assert!(!app.divider_pointer(&measured, (x, y), &press(0)).taken);
        assert!(!app.divider_key(&measured, Key::F8, false));
        assert!(!app.compare_split.has_keys());
    }

    #[test]
    fn the_divider_opens_where_it_was_left() {
        let (mut app, scratch, mut fonts) = comparing("divider-memory", 1);
        let memory = Memory::at(scratch.path("divider").join("panes.json"));
        app.compare_split = app.compare_split.clone().remembered_in(&memory);
        let before = layout(&mut app, &mut fonts);
        let (x, y) = centre(before.comparison.expect("two sides").split.grip, 1);
        drag(&mut app, &before, (x, y), (x + 80.0, y), 0);
        let left = layout(&mut app, &mut fonts)
            .comparison
            .expect("two sides")
            .split
            .first
            .width;
        assert_eq!(memory.recall("comparison"), Some(left));

        let (mut again, _again, mut fonts) = comparing("divider-memory-again", 1);
        again.compare_split = again.compare_split.clone().remembered_in(&memory);
        let opened = layout(&mut again, &mut fonts);
        assert_eq!(
            opened.comparison.expect("two sides").split.first.width,
            left
        );
    }
}
