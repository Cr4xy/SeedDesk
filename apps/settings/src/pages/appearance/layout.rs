use crate::localization::text as t;
use crate::pages::appearance::{
    app::{Action, App, Kind, Page, Scope, ThemeSample},
    geom::Rect,
    picker::Target,
    theme,
};
use seeddesk_app_drawing::widget_source;
use seeddesk_app_widgets::choice;
use seeddesk_app_widgets::scroll_view::Extent;
use seeddesk_app_widgets::status_line::{self, Line, StatusLine, Style, Words};
use seeddesk_app_widgets::tabs::{self, Part, TabStrip};
use seeddesk_ui::appearance::{metric, service::Output, Background, Placement, TextSize};

pub const DEFINITION: crate::pages::appearance::widget::WidgetSource = widget_source!(Definition);

#[derive(Clone)]
pub struct Control {
    pub action: Action,
    pub label: String,
    pub area: Rect,
    pub field: bool,
}

impl Control {
    fn new(action: Action, label: impl Into<String>, area: Rect) -> Self {
        Self {
            action,
            label: label.into(),
            area,
            field: action.is_field(),
        }
    }
}

#[derive(Clone)]
pub struct Heading {
    pub text: String,
    pub area: Rect,
}

#[derive(Clone, Default)]
pub struct ScreenMap {
    pub area: Rect,
    /// One rectangle per screen, in the order the outputs arrived, placed
    /// where that screen actually stands beside the others.
    pub tiles: Vec<Rect>,
}

pub struct Layout {
    pub window: Rect,
    /// The strip the pages are chosen from. Empty while the window is showing
    /// a message instead of a page.
    pub tabs: TabStrip,
    pub body: Rect,
    pub headings: Vec<Heading>,
    pub screens: ScreenMap,
    /// The colour picker this page is showing, if it is showing one: which
    /// colour it picks, its square of strengths, its strip of hues and the
    /// patch showing what it currently stands on.
    pub picker: Option<(Target, Rect, Rect, Rect)>,
    pub preview: Rect,
    pub controls: Vec<Control>,
    /// How tall the page's rows are and how much of them the body shows, in
    /// the pixels the page scrolls by.
    pub extent: Extent,
    /// The line along the bottom, saying what still needs attention, with
    /// the room at its far end where the button reading a notice in full
    /// stands. Nothing while the notice is being read.
    pub status: StatusLine,
}

impl Layout {
    pub fn hit(&self, x: f64, y: f64) -> Option<Action> {
        if let Some(Part::Tab(index)) = self.tabs.part_at(x, y) {
            return Page::ALL.get(index).map(|page| Action::Page(*page));
        }
        self.controls
            .iter()
            .rev()
            .find(|control| control.area.holds(x, y))
            .map(|control| control.action)
    }
}

struct Rows {
    body: Rect,
    y: i32,
    gap: i32,
    height: i32,
    heading_height: i32,
    all: bool,
    headings: Vec<Heading>,
    controls: Vec<Control>,
}

const MIN_PICKER_HEIGHT: i32 = 24;
pub(super) const PREVIEW_TOP_INSET: i32 = 8;

impl Rows {
    fn visible(&self, area: Rect) -> bool {
        area.y >= self.body.y && area.bottom() <= self.body.bottom()
    }
    fn take(&mut self, height: i32) -> Rect {
        let area = Rect::new(self.body.x, self.y, self.body.width, height);
        self.y += height + self.gap;
        area
    }
    /// A heading's line, which sits against the group it names rather than a
    /// whole row's gap away from it: a heading belongs to what follows it.
    fn heading(&mut self, text: &str) {
        let area = Rect::new(self.body.x, self.y, self.body.width, self.heading_height);
        self.y += self.heading_height + self.gap / 4;
        if self.visible(area) {
            self.headings.push(Heading {
                text: text.into(),
                area,
            });
        }
    }
    fn row(&mut self) -> Rect {
        control_in(self.take(self.height))
    }
    fn space(&mut self, height: i32) {
        self.y += height;
    }
    fn push(&mut self, action: Action, label: impl Into<String>, area: Rect) {
        if self.all || self.visible(area) {
            self.controls.push(Control::new(action, label, area));
        }
    }
    fn push_row(&mut self, action: Action, label: impl Into<String>) {
        let area = self.row();
        self.push(action, label, area);
    }
    fn segmented(&mut self, items: &[(Action, &str)]) {
        let row = self.row();
        for ((action, label), area) in items.iter().zip(choice::segments(row, items.len())) {
            self.push(*action, *label, area);
        }
    }
    fn split_row<I>(&mut self, items: I)
    where
        I: IntoIterator<Item = (Action, String)>,
        I::IntoIter: ExactSizeIterator,
    {
        let iter = items.into_iter();
        let areas = segments(self.row(), iter.len(), self.gap);
        for ((action, label), area) in iter.zip(areas) {
            self.push(action, label, area);
        }
    }
    fn theme_card(&mut self, sample: &ThemeSample, area: Rect) {
        if !self.all && !self.visible(area) {
            return;
        }
        let label = match &sample.source {
            Some(source) => crate::localization::message_with_detail(
                "theme-choice-repository",
                &[("theme", &sample.label), ("source", source)],
                "Theme from repository:",
                &format!("{}\n{source}", sample.label),
            ),
            None => crate::localization::message_with_detail(
                "theme-choice",
                &[("theme", &sample.label)],
                "Theme",
                &sample.label,
            ),
        };
        self.push(Action::Theme(sample.reference), label, area);
    }

    /// Keep the selected swatch in view when the whole catalogue would
    /// push the font controls off the page. A single-column window needs
    /// the full width for names and sources, so it keeps scrolling as usual.
    fn theme_choices(&mut self, app: &App, room: i32, row_height: i32) {
        let samples = app.theme_samples();
        let has_source = |row: &[ThemeSample]| row.iter().any(|s| s.source.is_some());
        let minimum = if has_source(&samples) {
            TextSize::LARGEST.metric(210)
        } else {
            210
        };
        let columns = ((self.body.width + self.gap) / (minimum + self.gap)).max(1) as usize;
        // Keep swatch height fixed at LARGEST so wheel-stepping text size doesn't shift the size
        // field past the pointer.
        let button =
            seeddesk_ui::appearance::theme::with(|t| t.spacing.widgets.shared_button_height);
        let swatch = row_height.max(TextSize::LARGEST.metric(button));
        let source = 2 * TextSize::LARGEST.metric(row_height);
        let slot = |row: &[ThemeSample]| if has_source(row) { source } else { swatch };
        let take_row = |rows: &mut Self, samples: &[ThemeSample]| {
            let row = rows.take(slot(samples));
            if has_source(samples) {
                Rect::centred_in(row, row.width, 2 * rows.height)
            } else {
                control_in(row)
            }
        };
        let grid_height: i32 = samples
            .chunks(columns)
            .map(|row| slot(row) + self.gap)
            .sum();
        if columns > 1 && grid_height > room {
            if !app.themes_expanded {
                let capacity = columns - 1;
                let selected = samples
                    .iter()
                    .position(|s| s.reference.as_str() == app.draft.theme.as_str())
                    .unwrap_or(0);
                let first = selected / capacity * capacity;
                let count = capacity.min(samples.len() - first);
                let row = take_row(self, &samples);
                let areas = segments(row, count + 1, self.gap);
                self.push(
                    Action::ToggleThemeList,
                    t("Show all themes"),
                    control_in(areas[0]),
                );
                // Keep the full command list in catalogue order. Only the
                // current group receives rectangles for painting and input.
                for (index, sample) in samples.iter().enumerate() {
                    if (first..first + count).contains(&index) {
                        self.theme_card(sample, areas[1 + index - first]);
                    } else if self.all {
                        self.theme_card(sample, Rect::EMPTY);
                    }
                }
                return;
            }
            self.push_row(Action::ToggleThemeList, t("Show fewer themes"));
        }
        for chunk in samples.chunks(columns) {
            let row = take_row(self, chunk);
            for (sample, area) in chunk.iter().zip(segments(row, chunk.len(), self.gap)) {
                self.theme_card(sample, area);
            }
        }
    }
    /// Lays out the colour square, hue strip, hex field, and optional reset button, capping the
    /// square at `room` so controls below it stay on screen.
    fn picker(
        &mut self,
        app: &App,
        target: Target,
        reset: Option<&str>,
        room: i32,
    ) -> (Target, Rect, Rect, Rect) {
        // Keep Primary picker height unscaled so wheel-stepping text size doesn't shift the size
        // field past the pointer.
        let preferred_height = match target {
            Target::Primary => 120,
            Target::Background => metric(120),
        };
        let square_height = preferred_height
            .min(self.body.height - self.height - self.gap * 2)
            .min(room)
            .max(MIN_PICKER_HEIGHT);
        let strip_width = metric(28);
        let area = self.take(square_height);
        let square = Rect::new(
            area.x,
            area.y,
            (area.width - strip_width - self.gap).max(1),
            area.height,
        );
        let strip = Rect::new(area.right() - strip_width, area.y, strip_width, area.height);
        self.push(
            Action::ColorSquare(target),
            t("Color strength and brightness"),
            square,
        );
        self.push(Action::ColorStrip(target), t("Hue"), strip);
        let row = self.row();
        let swatch_w = metric(56);
        let swatch = Rect::new(row.x, row.y, swatch_w, row.height);
        let hex_x = row.x + swatch_w + self.gap;
        if let Some(label) = reset {
            let rest = (row.width - swatch_w - self.gap * 2).max(2);
            let hex = Rect::new(hex_x, row.y, rest / 2, row.height);
            let reset_area = Rect::new(
                hex_x + rest / 2 + self.gap,
                row.y,
                rest - rest / 2,
                row.height,
            );
            self.push(
                Action::ColorHex(target),
                app.hex_field(target).display(),
                hex,
            );
            self.push(Action::ResetColor, label, reset_area);
        } else {
            let hex = Rect::new(
                hex_x,
                row.y,
                (row.width - swatch_w - self.gap).max(1),
                row.height,
            );
            self.push(
                Action::ColorHex(target),
                app.hex_field(target).display(),
                hex,
            );
        }
        (target, square, strip, swatch)
    }
}

pub fn control_in(row: Rect) -> Rect {
    let height = seeddesk_app_widgets::theme::button_height().min(row.height);
    Rect::centred_in(row, row.width, height)
}

fn segments(area: Rect, count: usize, gap: i32) -> Vec<Rect> {
    let count = count.max(1) as i32;
    let width = ((area.width - gap * (count - 1)) / count).max(1);
    (0..count)
        .map(|index| Rect::new(area.x + index * (width + gap), area.y, width, area.height))
        .collect()
}

pub fn compute(app: &App) -> Layout {
    compute_with(app, false)
}

/// The same control declarations, including controls outside the viewport.
pub fn command_controls(app: &App) -> Vec<Control> {
    compute_with(app, true).controls
}

fn compute_with(app: &App, all: bool) -> Layout {
    let h = theme::row_height();
    let width = app.width.max(1);
    let height = app.height.max(1);
    let pad = 12;
    let gap = 8;
    let notice_width = metric(124);
    let footer_height = |row: i32| row * 2 + gap * 3;
    let body_height = |row: i32| (height - row - gap * 2 - footer_height(row)).max(1);
    let footer = footer_height(h);
    let body = Rect::new(pad, h + gap * 2, (width - pad * 2).max(1), body_height(h));
    if app.notice_details {
        let area = Rect::new(
            pad,
            h + gap * 2,
            (width - pad * 2).max(1),
            (height - 2 * h - gap * 4).max(1),
        );
        return Layout {
            window: Rect::new(0, 0, width, height),
            tabs: tabs::lay_out(
                &app.text,
                Rect::EMPTY,
                &[],
                &theme::tab_strip(),
                tabs::Placement::default(),
            ),
            body: area,
            status: StatusLine::default(),
            headings: Vec::new(),
            screens: ScreenMap::default(),
            picker: None,
            preview: Rect::EMPTY,
            extent: Extent::default(),
            controls: vec![Control::new(
                Action::CloseNotice,
                t("Close details"),
                control_in(Rect::new(
                    pad,
                    height - h - gap,
                    (width - pad * 2).max(1),
                    h,
                )),
            )],
        };
    }
    // Pages form a full-width tab strip rather than buttons, with each tab registered as a control
    // so keyboard navigation reaches it.
    let tabs = tabs::lay_out(
        &app.text,
        Rect::new(0, 0, width, h + gap),
        &app.tab_strip(),
        &theme::tab_strip(),
        tabs::Placement::default(),
    );
    let controls = tabs
        .slots
        .iter()
        .zip(Page::ALL)
        .map(|(slot, page)| Control::new(Action::Page(page), page.label(), slot.visible))
        .collect();

    // Headings use tight 18-unit height (`HEADING`) rather than a full row so all initial controls
    // fit on screen without scrolling under Apply.
    const HEADING: i32 = 18;
    let heading_height = metric(HEADING);
    let mut rows = Rows {
        body,
        y: body.y - app.scroll.pixels(),
        gap,
        height: h,
        heading_height,
        all,
        headings: Vec::new(),
        controls,
    };
    let mut screens = ScreenMap::default();
    let mut picker = None;

    match app.page {
        Page::Background => {
            rows.heading(t("Screens"));
            screens = screen_map(app, rows.take(metric(100)));
            for (index, tile) in screens.tiles.iter().enumerate() {
                rows.push(Action::Screen(index), screen_label(app, index), *tile);
            }
            rows.heading(t("Change the background of"));
            rows.segmented(&Scope::ALL.map(|s| (Action::Scope(s), s.label())));
            // Placed after the scope selector because the lock-follow option depends on it; the
            // checkbox wording stays constant regardless of state.
            if app.editing_lock() {
                rows.push_row(
                    Action::LockFollow,
                    t("Show the desktop background here too"),
                );
            } else {
                rows.push_row(Action::AllScreens, t("Use one background on every screen"));
            }

            rows.heading(t("Background"));
            rows.segmented(&Kind::ALL.map(|k| (Action::Kind(k), k.label())));
            match app.kind {
                Kind::Original => {}
                Kind::Picture => {
                    rows.push_row(
                        Action::Path,
                        if app.path.text().is_empty() {
                            t("Picture file").into()
                        } else {
                            app.path.display()
                        },
                    );
                    rows.split_row([
                        (Action::Choose, t("Choose a picture…").into()),
                        (Action::Import, t("Use this file").into()),
                    ]);
                    if matches!(app.background(), Background::Image { .. }) {
                        rows.heading(t("How it fits the screen"));
                        rows.segmented(
                            &Placement::ALL.map(|p| (Action::Placement(p), t(p.label()))),
                        );
                    }
                    if let Background::Image {
                        placement: Placement::Fill,
                        position,
                        ..
                    } = app.background()
                    {
                        rows.heading(&crate::localization::message(
                            "crop-position",
                            &[
                                ("across", &(position[0] / 10).to_string()),
                                ("down", &(position[1] / 10).to_string()),
                            ],
                        ));
                        rows.split_row([
                            (Action::CropLeft, t("◀ Left").into()),
                            (Action::CropRight, t("Right ▶").into()),
                            (Action::CropUp, t("▲ Up").into()),
                            (Action::CropDown, t("▼ Down").into()),
                        ]);
                    }
                }
                Kind::Solid => {
                    picker = Some(rows.picker(app, Target::Background, None, i32::MAX));
                }
            }
        }
        Page::Appearance => {
            let review = app.requests_permissions();
            if review {
                rows.push_row(
                    Action::ThemePermissions,
                    t("Theme effects need permissions · Review"),
                );
            } else {
                rows.heading(t("Theme"));
            }
            let unavailable = app.unavailable_theme().is_some();
            if unavailable {
                rows.heading(t("Original is shown · selected theme unavailable"));
                rows.heading(t("Your selection is kept until the theme returns"));
            }
            if app.catalogue_error.is_some() {
                rows.heading(t("Theme list unavailable · last valid themes remain"));
            }
            // Fit catalogue grid at TextSize::LARGEST so text-size edits don't reflow rows under
            // the pointer.
            let below_plane = |row: i32, heading: i32| {
                let controls = 4 * (row + gap) + 2 * heading;
                let first_sample = PREVIEW_TOP_INSET + row;
                gap + controls + gap + first_sample
            };
            let row = crate::theme::spacing(|s| s.page_appearance_row_height);
            let tallest = TextSize::LARGEST.metric(row);
            let heading = TextSize::LARGEST.metric(HEADING) + gap / 4;
            // Theme and primary colour headings, plus any catalogue notices.
            let headings =
                2 + 2 * i32::from(unavailable) + i32::from(app.catalogue_error.is_some());
            let grid_room = body_height(tallest)
                - if review { tallest + gap - heading } else { 0 }
                - headings * heading
                - below_plane(tallest, heading)
                - MIN_PICKER_HEIGHT;
            rows.theme_choices(app, grid_room, row);

            match app.theme_keeping_its_own_accent() {
                Some(theme_name) => rows.heading(&crate::localization::message_with_detail(
                    "theme-accent",
                    &[("theme", &theme_name)],
                    "theme-accent-heading",
                    &theme_name,
                )),
                None => rows.heading(t("Primary color · marks, focus rings and selections")),
            }
            // The colour square gives up what the rows under it need, so the
            // text size and the fonts are on the screen at the size the
            // window opens at, whatever the text size.
            let room = body.bottom()
                - (rows.y + app.scroll.pixels())
                - below_plane(h, heading_height + gap / 4);
            let reset = if app.draft.accent.is_original() {
                t("✓ Reset to default")
            } else {
                t("Reset to default")
            };
            picker = Some(rows.picker(app, Target::Primary, Some(reset), room));

            rows.heading(&crate::localization::message(
                "text-size-range",
                &[
                    (
                        "minimum",
                        &seeddesk_ui::appearance::TextSize::MINIMUM_PERCENT.to_string(),
                    ),
                    (
                        "maximum",
                        &seeddesk_ui::appearance::TextSize::MAXIMUM_PERCENT.to_string(),
                    ),
                ],
            ));
            rows.split_row([
                (Action::TextSize, app.text_size.field().display()),
                (Action::ResetTextSize, t("Reset to default").into()),
            ]);

            rows.heading(t("Fonts"));
            rows.push_row(
                Action::Font,
                crate::localization::message(
                    "interface-font",
                    &[("font", app.draft.interface_font.label())],
                ),
            );
            rows.push_row(
                Action::Mono,
                crate::localization::message(
                    "monospace-font",
                    &[("font", app.draft.monospace_font.label())],
                ),
            );
        }
    }

    rows.space(gap);
    let preview_height = match app.page {
        Page::Background => metric(220),
        Page::Appearance => h * 8,
    };
    let preview = Rect::new(body.x, rows.y, body.width, preview_height);
    if app.page == Page::Appearance {
        let left = preview.x + 10;
        let top = preview.y + PREVIEW_TOP_INSET;
        let inner = preview.width - 20;
        rows.push(
            Action::PreviewButton,
            crate::localization::message(
                "test-button",
                &[("count", &app.preview_clicks.to_string())],
            ),
            control_in(Rect::new(left, top + h * 3, (inner / 2 - 8).max(1), h)),
        );
        rows.push(
            Action::PreviewField,
            app.preview_field.display(),
            control_in(Rect::new(
                left + inner / 2,
                top + h * 3,
                (inner / 2).max(1),
                h,
            )),
        );
        rows.push(
            Action::PreviewMenu,
            t("Open preview menu ▾"),
            control_in(Rect::new(left, top + h * 4, inner, h)),
        );
        if app.preview_menu {
            rows.push(
                Action::PreviewMenuItem,
                t("Open containing folder… (preview)"),
                Rect::new(left + 6, top + h * 5, inner - 12, h),
            );
        }
    }
    rows.y += preview_height + gap;
    let extent = Extent::pixels(rows.y + app.scroll.pixels() - body.y, body.height);
    let Rows {
        headings,
        mut controls,
        ..
    } = rows;

    // Footer holds only Apply (and Try again if a read failed); no global Cancel/Reset button is
    // offered because changes are undone per control.
    let footer_row = Rect::new(pad, height - footer + gap, (width - pad * 2).max(1), h);
    let apply_row = if app.can_retry() {
        let parts = segments(footer_row, 2, gap);
        controls.push(Control::new(
            Action::Retry,
            t("Try again"),
            control_in(parts[0]),
        ));
        parts[1]
    } else {
        footer_row
    };
    controls.push(Control::new(
        Action::Apply,
        t("Apply"),
        control_in(apply_row),
    ));
    // The line along the bottom stands in the middle of the row under Apply
    // that the footer keeps for it, so nothing above it moves. While a notice
    // stands, the button reading it in full stands at its far end.
    let row = Rect::new(0, height - h - gap, width, h);
    let bar = status_style().height;
    let status = status(
        app,
        Rect::new(0, row.y + (row.height - bar) / 2, width, bar),
        notice_width,
    );
    if !status.kept.is_empty() {
        controls.push(Control::new(
            Action::Notice,
            t("Read message…"),
            status.kept,
        ));
    }
    Layout {
        window: Rect::new(0, 0, width, height),
        tabs,
        body,
        headings,
        screens,
        picker,
        preview,
        controls,
        extent,
        status,
    }
}

/// How the line along the bottom is drawn: the shared line, standing on the
/// page itself like the rest of the footer.
fn status_style() -> Style {
    Style {
        ground: None,
        divider: None,
        ..Style::document()
    }
}

pub const STATUS_DEFINITION: crate::pages::appearance::widget::WidgetSource =
    widget_source!(Definition);

/// Lays out the status line reserving `button` width at the far end for the full-notice button.
/// Omits success messages (changes are visible directly) and prioritizes errors, busy work, then
/// preview state.
fn status(app: &App, area: Rect, button: i32) -> StatusLine {
    let words = app.notice.or_else(|| {
        if app.busy || app.bootstrap_pending() {
            Words::quiet(t("Preparing your appearance…"))
        } else if let Some(failure) = &app.bootstrap_failure {
            Words::trouble(failure.clone())
        } else if app.draft != app.saved.preferences {
            Words::quiet(t("Preview only · Apply to use these choices"))
        } else {
            Words::default()
        }
    });
    let keep = if app.notice.is_empty() { 0 } else { button };
    status_line::lay_out(
        &app.text,
        area,
        Line::new(words).keep(keep),
        &status_style(),
    )
}

pub struct NoticeText {
    pub lines: Vec<String>,
    pub line_height: i32,
    /// How many lines there are and how many of them `body` shows, in the
    /// lines the message scrolls by.
    pub extent: Extent,
}

pub fn notice_text(app: &App, body: Rect) -> NoticeText {
    let size = seeddesk_app_widgets::theme::text_size();
    let line_height = app.text.line_height(size) + 4;
    let lines = seeddesk_app_drawing::text::wrap(
        &app.text,
        crate::pages::appearance::paint::notice_in_full(app),
        body.width,
        size,
    );
    let capacity = usize::try_from(body.height / line_height)
        .unwrap_or(0)
        .max(1);
    NoticeText {
        extent: Extent::new(lines.len(), capacity),
        lines,
        line_height,
    }
}

/// Renders a scaled-down spatial map of outputs in their desktop arrangement because connector
/// names alone do not tell the user which physical screen is which.
fn screen_map(app: &App, area: Rect) -> ScreenMap {
    let mut map = ScreenMap {
        area,
        tiles: Vec::new(),
    };
    let Some(first) = app.outputs.first() else {
        return map;
    };
    // In whole screen coordinates rather than window ones, because a desktop
    // may be laid out anywhere in a very wide plane and the arithmetic that
    // finds its extent must not be the thing that gives out.
    let (mut left, mut top) = (i64::from(first.x), i64::from(first.y));
    let (mut right, mut bottom) = (left + i64::from(first.width), top + i64::from(first.height));
    for output in &app.outputs[1..] {
        let (x, y) = (i64::from(output.x), i64::from(output.y));
        left = left.min(x);
        top = top.min(y);
        right = right.max(x + i64::from(output.width));
        bottom = bottom.max(y + i64::from(output.height));
    }
    let span_x = (right - left).max(1) as f64;
    let span_y = (bottom - top).max(1) as f64;
    let inset = area.inset_xy(4, 4);
    let scale = (f64::from(inset.width) / span_x).min(f64::from(inset.height) / span_y);
    let drawn_width = (span_x * scale).round().clamp(1.0, f64::from(inset.width)) as i32;
    let drawn_height = (span_y * scale).round().clamp(1.0, f64::from(inset.height)) as i32;
    let origin_x = inset.x + (inset.width - drawn_width) / 2;
    let origin_y = inset.y + (inset.height - drawn_height) / 2;
    for output in &app.outputs {
        let place = |value: i64, from: i64| ((value - from) as f64 * scale).round() as i32;
        let span = |value: u32| (f64::from(value) * scale).round().max(1.0) as i32;
        // Clamp tile origin inside `inset` with at least 2px margin before clamping width/height,
        // ensuring tiny screens remain clickable/visible and stay within the map bounds.
        let x = (origin_x + place(i64::from(output.x), left))
            .clamp(inset.x, (inset.right() - 2).max(inset.x));
        let y = (origin_y + place(i64::from(output.y), top))
            .clamp(inset.y, (inset.bottom() - 2).max(inset.y));
        map.tiles.push(Rect::new(
            x,
            y,
            span(output.width).max(2).min((inset.right() - x).max(1)),
            span(output.height).max(2).min((inset.bottom() - y).max(1)),
        ));
    }
    map
}

/// What one screen in the map is called, which is also what anything reading
/// this window is told it is. The number is where it stands in the list the
/// desktop reported; the size is what tells two screens apart at a glance.
pub fn screen_label(app: &App, index: usize) -> String {
    match app.outputs.get(index) {
        Some(output) => crate::localization::message(
            "screen-resolution",
            &[
                ("number", &(index + 1).to_string()),
                ("resolution", &resolution(output)),
            ],
        ),
        None => {
            crate::localization::message("screen-number", &[("number", &(index + 1).to_string())])
        }
    }
}

/// A screen's resolution, as a person knows their screen by. That is its own
/// pixels rather than the space it takes in the layout, which a scaled screen
/// has fewer of: a 4K screen at 200% is 3840×2160, not 1920×1080.
pub fn resolution(output: &Output) -> String {
    format!("{}×{}", output.pixel_width, output.pixel_height)
}
