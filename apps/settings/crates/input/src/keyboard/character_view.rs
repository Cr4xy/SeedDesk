//! Presentation-only Unicode character reference; search/copy state lives in
//! `super::characters::Model`.
//! Presses identify characters by scalar rather than list index so arriving results under a held
//! press cannot retarget a release.

use crate::localization::text as t;
use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::text::Align;
use seeddesk_app_drawing::widget_source;
use seeddesk_app_widgets::field::Field;
use seeddesk_app_widgets::scroll_view::{Extent, ScrollView};
use seeddesk_app_widgets::scrollbar::Scrollbar;
use seeddesk_ui::{ButtonState, TextFieldModifiers};

use super::app::{self, App, Key, Target};
use super::characters::{AliasKind, Character, CopyFailure, CopyState, Scalar, State};
use super::geom::Rect;
use super::inspect::Hit;
use super::layout;
use super::paint::Brush;
use super::theme;
use super::widget::{Hierarchy, WidgetSource};

pub const DEFINITION: WidgetSource = widget_source!(Definition);
pub const DRAW: WidgetSource = widget_source!(Draw);
pub const ACTION: WidgetSource = widget_source!(Action);

pub struct View {
    pub search: Field,
    /// Results scroll offset in rows, plus active scrollbar thumb drag state.
    pub scroll: ScrollView,
    /// Staged Copy scalar waiting for the page adapter's clipboard; consumed in the same event that
    /// requested it.
    pub copy: Option<Scalar>,
    pub page: usize,
    /// First scalar of the last seen results, used to scroll back to the top when a new page or
    /// answer arrives.
    top: Option<Scalar>,
}

impl Default for View {
    fn default() -> Self {
        Self {
            search: Field::new(""),
            scroll: ScrollView::new(),
            copy: None,
            page: 0,
            top: None,
        }
    }
}

pub const FIRST_PAGE: usize = 0;
pub const NEXT_PAGE: usize = 1;
pub const RETRY: usize = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row {
    pub scalar: Scalar,
    /// Where it stands in the current page, for keyboard movement only.
    pub at: usize,
    pub area: Rect,
    pub glyph: Rect,
    pub name: Rect,
    pub code: Rect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Review {
    pub area: Rect,
    pub glyph: Rect,
    pub caption: Rect,
    pub code: Rect,
    pub name: Rect,
    pub aliases: Rect,
    pub copy: Rect,
    pub copied: Rect,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ViewLayout {
    pub area: Rect,
    pub title: Rect,
    pub close: Rect,
    pub search: Rect,
    pub search_text: Rect,
    /// Visible results panel; clips pointer hit-testing for rows.
    pub panel: Rect,
    pub rows_area: Rect,
    pub rows: Vec<Row>,
    pub note: Rect,
    pub bar: Scrollbar,
    pub extent: Extent,
    pub more: Rect,
    pub buttons: [Rect; 3],
    pub review: Review,
}

fn metric(pixels: i32) -> i32 {
    seeddesk_ui::appearance::metric(pixels)
}

#[must_use]
pub fn compute(app: &App) -> ViewLayout {
    let area = layout::compute(app).body;
    let gap = theme::role_gap();
    let (top, rest) = area.split_top(theme::heading_height().max(theme::button_height()));
    let (title, close) = top.split_right(metric(110).min(top.width / 3));
    let close = Rect::centred_in(close, close.width, theme::button_height().min(close.height));
    let (_, rest) = rest.split_top(gap);
    let (search, rest) = rest.split_top(theme::field_height());
    let (_, rest) = rest.split_top(gap);

    let (list, review) = rest.split_right(rest.width * 2 / 5);
    let (_, review) = review.split_left(gap);

    let (panel, footer) = list.split_bottom(theme::button_height());
    let panel = Rect::new(panel.x, panel.y, panel.width, (panel.height - gap).max(0));
    let inside = panel.inset(1);
    let (rows_area, track) = inside.split_right(theme::role_scrollbar_width().min(inside.width));
    let visible = if rows_area.height < theme::row_height() {
        0
    } else {
        (rows_area.height / theme::row_height()) as usize
    };
    let characters = app.characters.rows();
    let extent = Extent::new(characters.len(), visible);
    let first = app.character_view.scroll.within(extent);
    let rows = characters
        .iter()
        .enumerate()
        .skip(first)
        .take(visible)
        .map(|(at, character)| {
            let area = Rect::new(
                rows_area.x,
                rows_area.y + ((at - first) as i32) * theme::row_height(),
                rows_area.width,
                theme::row_height(),
            );
            let inside = area.inset_xy(metric(8), 0);
            let (glyph, rest) = inside.split_left(metric(32).min(inside.width));
            let (_, rest) = rest.split_left(metric(8));
            let (name, code) = rest.split_right(metric(84).min(rest.width / 3));
            Row {
                scalar: character.scalar,
                at,
                area,
                glyph,
                name,
                code,
            }
        })
        .collect();

    let width = metric(104);
    let (more, buttons) = footer.split_right((width * 3 + gap * 2).min(footer.width));
    let more = Rect::new(more.x, more.y, (more.width - gap).max(0), more.height);
    let (first_page, rest) = buttons.split_left(width);
    let (_, rest) = rest.split_left(gap);
    let (next_page, rest) = rest.split_left(width);
    let (_, retry) = rest.split_left(gap);

    let inner = review.inset(metric(12));
    let (glyph, rest) = inner.split_top(metric(96));
    let (caption, rest) = rest.split_top(metric(34));
    let (_, rest) = rest.split_top(metric(6));
    let (code, rest) = rest.split_top(metric(22));
    let (name, rest) = rest.split_top(metric(22));
    let (aliases, bottom) = rest.split_bottom(theme::button_height() + metric(22));
    let (copy, copied) = bottom.split_top(theme::button_height());
    let copy = Rect::new(copy.x, copy.y, metric(150).min(copy.width), copy.height);

    ViewLayout {
        area,
        title,
        close,
        search,
        search_text: search.inset_xy(theme::role_field_padding(), 0),
        panel,
        rows_area,
        rows,
        note: Rect::new(
            rows_area.x + metric(10),
            rows_area.y,
            (rows_area.width - metric(20)).max(0),
            theme::row_height(),
        ),
        bar: app.character_view.scroll.bar(track, extent),
        extent,
        more,
        buttons: [first_page, next_page, retry],
        review: Review {
            area: review,
            glyph,
            caption,
            code,
            name,
            aliases,
            copy,
            copied,
        },
    }
}

#[must_use]
pub fn target(app: &App, x: f64, y: f64) -> Option<Target> {
    let view = compute(app);
    if view.close.holds(x, y) {
        return Some(Target::CharacterClose);
    }
    if view.search.holds(x, y) {
        return Some(Target::CharacterSearch);
    }
    if view.bar.press(x, y).is_some() {
        return Some(Target::CharacterScrollbar);
    }
    if let Some(row) = view.rows.iter().find(|row| row.area.holds(x, y)) {
        return Some(Target::CharacterRow(row.scalar));
    }
    if let Some(index) = view.buttons.iter().position(|area| area.holds(x, y)) {
        return Some(Target::CharacterPage(index));
    }
    if view.review.copy.holds(x, y) {
        return app
            .characters
            .review()
            .map(|character| Target::CharacterCopy(character.scalar));
    }
    None
}

#[must_use]
pub fn enabled(app: &App, target: Target) -> bool {
    let model = &app.characters;
    let open = model.is_open();
    match target {
        // Under an open shortcut list the search would take every key
        // without ever being seen.
        Target::FindCharacter => !open && !app.shortcuts.open,
        Target::CharacterClose | Target::CharacterSearch | Target::CharacterScrollbar => open,
        // Rows still on the window while a fresh answer is awaited stay
        // visible but cannot be chosen.
        Target::CharacterRow(_) => open && *model.state() == State::Ready,
        Target::CharacterCopy(scalar) => {
            open && !model.busy() && model.review().is_some_and(|row| row.scalar == scalar)
        }
        Target::CharacterPage(FIRST_PAGE) => open && !model.busy() && app.character_view.page > 0,
        Target::CharacterPage(NEXT_PAGE) => open && !model.busy() && model.has_next(),
        Target::CharacterPage(RETRY) => {
            open && matches!(model.state(), State::Error(_) | State::Unavailable)
        }
        _ => false,
    }
}

#[must_use]
pub fn state_words(app: &App) -> String {
    let model = &app.characters;
    match model.state() {
        State::Closed => String::new(),
        State::Loading => t("Reading the character names…").to_owned(),
        State::Searching => t("Searching…").to_owned(),
        State::Empty => t("Type a name or part of one, or a code such as U+00B1.").to_owned(),
        State::NoMatch => t("No character has a name like that.").to_owned(),
        State::Ready if model.has_next() => t("More matches are on the next page.").to_owned(),
        State::Ready => t("These are all the matches.").to_owned(),
        State::Error(reason) => {
            crate::localization::message("character-search-failed", &[("reason", reason)])
        }
        State::Unavailable => t("The search could not start. Try again.").to_owned(),
    }
}

fn trouble(app: &App) -> bool {
    matches!(app.characters.state(), State::Error(_) | State::Unavailable)
}

#[must_use]
pub fn name_of(character: &Character) -> &str {
    character
        .name
        .as_deref()
        .or_else(|| character.aliases.first().map(|alias| alias.name.as_str()))
        .unwrap_or_else(|| t("No formal name"))
}

#[must_use]
pub fn row_label(character: &Character) -> String {
    crate::localization::message(
        "character-row",
        &[
            ("code", &character.scalar.codepoint()),
            ("name", name_of(character)),
        ],
    )
}

fn alias_kind(kind: AliasKind) -> &'static str {
    match kind {
        AliasKind::Correction => t("Correction"),
        AliasKind::Control => t("Control name"),
        AliasKind::Alternate => t("Alternate name"),
        AliasKind::Figment => t("Figment"),
        AliasKind::Abbreviation => t("Abbreviation"),
    }
}

#[must_use]
pub fn alias_lines(character: &Character) -> Vec<String> {
    character
        .aliases
        .iter()
        .map(|alias| {
            crate::localization::message(
                "character-alias",
                &[("kind", alias_kind(alias.kind)), ("name", &alias.name)],
            )
        })
        .collect()
}

/// Control characters have no visible form and would be indistinguishable from a missing glyph.
fn invisible(scalar: Scalar) -> bool {
    scalar.value().is_control()
}

/// What the line under the large drawing says. Nothing here can ask a font
/// whether it really has the character, so the drawing claims nothing.
#[must_use]
pub fn caption(character: &Character) -> &'static str {
    if invisible(character.scalar) {
        t("A control character has no glyph to show.")
    } else {
        t("Some characters are invisible or unavailable in these fonts.")
    }
}

/// Status message for the last Copy of `character` and whether it indicates a failure.
#[must_use]
pub fn copied_words(app: &App, character: &Character) -> Option<(String, bool)> {
    match app.characters.copy_state() {
        CopyState::Idle => None,
        CopyState::Copied(scalar) if *scalar == character.scalar => Some((
            crate::localization::message(
                "character-copied",
                &[("code", &character.scalar.codepoint())],
            ),
            false,
        )),
        CopyState::Copied(_) => None,
        CopyState::Refused(reason) => Some((
            match reason {
                CopyFailure::Pending => t("Wait for the search to finish, then copy again."),
                CopyFailure::Unavailable => t(
                    "The clipboard did not take the character. What it held before is unchanged.",
                ),
                CopyFailure::Closed | CopyFailure::NoSelection | CopyFailure::SelectionChanged => {
                    t("The character changed before it was copied. Copy again.")
                }
            }
            .to_owned(),
            true,
        )),
    }
}

pub fn draw(canvas: &mut Canvas, app: &App) {
    let view = compute(app);
    let mut b = Brush::new(canvas, &app.text);
    b.text.heading().draw_in(
        b.canvas,
        view.title,
        Align::Left,
        t("Find a character"),
        theme::title_size(),
        theme::role_text(),
    );
    b.plain_button(
        view.close,
        t("Close"),
        app.button_state(Target::CharacterClose, true),
    );
    b.field(
        view.search,
        view.search_text,
        &app.character_view.search,
        app.searching,
        t("Search by name, or type a code such as U+00B1"),
    );
    b.panel(view.panel);

    let ready = *app.characters.state() == State::Ready;
    let selected = app.characters.selected();
    for row in &view.rows {
        let Some(character) = app.characters.rows().get(row.at) else {
            continue;
        };
        // Rows that cannot be chosen while an answer is awaited stay selectable.
        let _control = ready.then(seeddesk_app_drawing::shown_text::control);
        let chosen = ready && selected == Some(row.scalar);
        let state = app.button_state(Target::CharacterRow(row.scalar), ready);
        b.list_row(row.area, state, chosen);
        let ink = if ready {
            theme::role_text()
        } else {
            theme::role_text_muted()
        };
        if !invisible(row.scalar) {
            b.draw(
                row.glyph,
                Align::Centre,
                &row.scalar.value().to_string(),
                theme::title_size(),
                ink,
            );
        }
        b.text(
            row.name,
            name_of(character),
            if character.name.is_some() {
                ink
            } else {
                theme::role_text_muted()
            },
        );
        b.small(
            row.code,
            Align::Right,
            &row.scalar.codepoint(),
            theme::role_text_muted(),
        );
    }
    let state_colour = if trouble(app) {
        crate::theme::role_text_error()
    } else {
        theme::role_text_muted()
    };
    if view.rows.is_empty() {
        b.text(view.note, &state_words(app), state_colour);
    }
    view.bar
        .paint(b.canvas, seeddesk_app_widgets::scrollbar::Look::standard());
    if !view.rows.is_empty() {
        b.small(view.more, Align::Left, &state_words(app), state_colour);
    }
    for (index, label) in [t("First page"), t("Next page"), t("Try again")]
        .into_iter()
        .enumerate()
    {
        let target = Target::CharacterPage(index);
        b.plain_button(
            view.buttons[index],
            label,
            app.button_state(target, enabled(app, target)),
        );
    }
    review(&mut b, app, &view.review);
}

fn review(b: &mut Brush<'_, '_>, app: &App, review: &Review) {
    b.panel(review.area);
    let Some(character) = app.characters.review() else {
        if *app.characters.state() == State::Ready {
            b.small(
                review.glyph,
                Align::Centre,
                t("Choose a character to see its names and copy it."),
                theme::role_text_muted(),
            );
        }
        b.plain_button(review.copy, t("Copy character"), ButtonState::Disabled);
        return;
    };
    if invisible(character.scalar) {
        b.draw(
            review.glyph,
            Align::Centre,
            t("No visible form"),
            theme::text_size(),
            theme::role_text_muted(),
        );
    } else {
        b.draw(
            review.glyph,
            Align::Centre,
            &character.scalar.value().to_string(),
            theme::title_size() * 3.0,
            theme::role_text(),
        );
    }
    b.small(
        review.caption,
        Align::Centre,
        caption(character),
        theme::role_text_muted(),
    );
    b.text(
        review.code,
        &character.scalar.codepoint(),
        theme::role_text(),
    );
    b.text(
        review.name,
        character
            .name
            .as_deref()
            .unwrap_or_else(|| t("No formal name")),
        if character.name.is_some() {
            theme::role_text()
        } else {
            theme::role_text_muted()
        },
    );
    let line = metric(18);
    for (index, alias) in alias_lines(character).iter().enumerate() {
        let area = Rect::new(
            review.aliases.x,
            review.aliases.y + index as i32 * line,
            review.aliases.width,
            line,
        );
        if area.bottom() > review.aliases.bottom() {
            break;
        }
        b.muted(area, alias);
    }
    let target = Target::CharacterCopy(character.scalar);
    b.plain_button(
        review.copy,
        t("Copy character"),
        app.button_state(target, enabled(app, target)),
    );
    if let Some((words, trouble)) = copied_words(app, character) {
        b.small(
            review.copied,
            Align::Left,
            &words,
            if trouble {
                crate::theme::role_text_error()
            } else {
                theme::role_text_muted()
            },
        );
    }
}

pub fn key(app: &mut App, key: Key, modifiers: TextFieldModifiers, typed: Option<&str>) -> bool {
    let count = app.characters.rows().len() as isize;
    match key {
        Key::Up => select_by(app, -1),
        Key::Down => select_by(app, 1),
        Key::Home => select_by(app, -count),
        Key::End => select_by(app, count),
        Key::PageUp | Key::PageDown => {
            let extent = compute(app).extent;
            let pages = if key == Key::PageUp { -1 } else { 1 };
            app.character_view.scroll.page_by(pages, 0, extent)
        }
        // Enter with a selected character copies via the command table; here none is selected yet,
        // so Enter picks the first result.
        Key::Enter => app.characters.selected().is_none() && select_by(app, 1),
        Key::Escape => {
            if app.character_view.search.is_empty() {
                app.close_character_view();
            } else {
                app.character_view.search.set("");
                query_changed(app);
            }
            true
        }
        Key::Field(_) | Key::Character => {
            let (handled, changed) =
                app::edit_field(&mut app.character_view.search, key, modifiers, typed);
            if changed {
                query_changed(app);
            }
            handled
        }
        Key::Tab(_) => false,
    }
}

pub fn query_changed(app: &mut App) {
    let query = app.character_view.search.text().to_owned();
    app.character_view.page = 0;
    app.query_characters(query);
}

fn select_by(app: &mut App, by: isize) -> bool {
    if *app.characters.state() != State::Ready || app.characters.rows().is_empty() {
        return false;
    }
    let rows = app.characters.rows();
    let last = rows.len() - 1;
    let at = app
        .characters
        .selected()
        .and_then(|selected| rows.iter().position(|row| row.scalar == selected));
    let next = match at {
        Some(at) => (at as isize).saturating_add(by).clamp(0, last as isize) as usize,
        None if by < 0 => last,
        None => 0,
    };
    let scalar = rows[next].scalar;
    let chose = app.select_character(scalar);
    let extent = compute(app).extent;
    let moved = app.character_view.scroll.reveal(next, 1, extent);
    chose || moved
}

pub fn carry_out(app: &mut App, target: Target) {
    if !enabled(app, target) {
        return;
    }
    match target {
        Target::CharacterClose => app.close_character_view(),
        Target::CharacterRow(scalar) => {
            app.select_character(scalar);
        }
        Target::CharacterCopy(scalar) => app.character_view.copy = Some(scalar),
        Target::CharacterPage(FIRST_PAGE) => {
            app.character_view.page = 0;
            app.characters.first_page();
        }
        Target::CharacterPage(NEXT_PAGE) => {
            if app.characters.next_page() {
                app.character_view.page += 1;
            }
        }
        Target::CharacterPage(RETRY) => {
            app.character_view.page = 0;
            app.characters.retry();
        }
        _ => {}
    }
}

pub fn follow(app: &mut App) {
    let top = app.characters.rows().first().map(|row| row.scalar);
    if top != app.character_view.top {
        app.character_view.top = top;
        app.character_view.scroll = ScrollView::new();
    }
}

pub fn inspect(app: &App, nodes: &mut Hierarchy, x: f64, y: f64) {
    let view = compute(app);
    let mut hit = Hit { nodes, x, y };
    let control = [DRAW, layout::HIT_TEST, ACTION, DEFINITION];
    let draw = [DRAW];
    hit.group(
        view.area,
        "group",
        t("Find a character"),
        &[DEFINITION, DRAW],
    );
    if hit.button(view.close, true, &control, || t("Close"))
        || hit.leaf(view.search, "text-field", true, &control, || {
            let text = app.character_view.search.text();
            if text.is_empty() {
                t("Search by name, or type a code such as U+00B1")
            } else {
                text
            }
        })
    {
        return;
    }
    if view.bar.press(x, y).is_some() {
        hit.nodes.push_rect(
            t("Scroll the characters"),
            "scrollbar",
            true,
            view.bar.track,
            &control,
        );
    } else if view.panel.holds(x, y) {
        hit.group(view.panel, "list", t("Characters"), &[DRAW, DEFINITION]);
        if let Some(row) = view.rows.iter().find(|row| row.area.holds(x, y)) {
            if let Some(character) = app.characters.rows().get(row.at) {
                hit.nodes.push_rect(
                    row_label(character),
                    "button",
                    enabled(app, Target::CharacterRow(row.scalar)),
                    row.area,
                    &control,
                );
            }
        } else if view.rows.is_empty() {
            hit.text(view.note, &draw, || state_words(app));
        }
    } else if let Some(index) = view.buttons.iter().position(|area| area.holds(x, y)) {
        let label = [t("First page"), t("Next page"), t("Try again")][index];
        hit.nodes.push_rect(
            label,
            "button",
            enabled(app, Target::CharacterPage(index)),
            view.buttons[index],
            &control,
        );
    } else if !view.rows.is_empty() && hit.text(view.more, &draw, || state_words(app)) {
    } else if view.review.area.holds(x, y) {
        inspect_review(app, &view.review, &mut hit, &control);
    } else {
        hit.label(view.title, &draw, || t("Find a character"));
    }
}

fn inspect_review(app: &App, review: &Review, hit: &mut Hit<'_>, control: &[WidgetSource]) {
    let draw = [DRAW];
    hit.group(
        review.area,
        "group",
        t("The character under review"),
        &[DRAW, DEFINITION],
    );
    let Some(character) = app.characters.review() else {
        hit.button(review.copy, false, control, || t("Copy character"));
        return;
    };
    let copy_enabled = enabled(app, Target::CharacterCopy(character.scalar));
    let _ = hit.button(review.copy, copy_enabled, control, || t("Copy character"))
        // What is reported is the character, never a claim that a font drew it.
        || hit.text(review.glyph, &draw, || {
            if invisible(character.scalar) {
                t("No visible form").to_owned()
            } else {
                character.scalar.value().to_string()
            }
        })
        || hit.text(review.caption, &draw, || caption(character))
        || hit.text(review.code, &draw, || character.scalar.codepoint())
        || hit.text(review.name, &draw, || {
            character
                .name
                .as_deref()
                .unwrap_or_else(|| t("No formal name"))
        })
        // Every other name, whether or not it all fitted on the card.
        || hit.text(review.aliases, &draw, || alias_lines(character).join("\n"))
        || (review.copied.holds(hit.x, hit.y)
            && copied_words(app, character).is_some_and(|(words, _)| {
                hit.nodes.push_rect(words, "text", false, review.copied, &draw);
                true
            }));
}

#[must_use]
pub fn probes(app: &App) -> Vec<Rect> {
    let view = compute(app);
    let review = view.review;
    let mut probes = vec![
        view.title,
        view.close,
        view.search,
        view.bar.track,
        view.more,
        review.glyph,
        review.caption,
        review.code,
        review.name,
        review.aliases,
        review.copy,
        review.copied,
    ];
    probes.extend(view.buttons);
    if view.rows.is_empty() {
        probes.push(view.note);
    }
    probes.extend(view.rows.iter().map(|row| row.area));
    probes
}

#[must_use]
pub fn selected_node(app: &App, label: &str) -> Option<bool> {
    let character = app.characters.review()?;
    (label == row_label(character)).then_some(true)
}
