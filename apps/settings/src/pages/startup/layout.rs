use crate::pages::startup::{
    app::{App, ScrollPane, Target},
    background,
    widget::WidgetSource,
};
use crate::service_locale::{format as locale_format, text as locale_text};
use crate::theme::{scaled_spacing, spacing};
use seeddesk_app_drawing::geom::Rect;
use seeddesk_app_drawing::widget_source;
use seeddesk_app_widgets::{
    controls::{ButtonStyle, Look, WrappedLabel},
    scroll_view::Extent,
    scrollbar::Scrollbar,
    split_pane::{Sizes, Split, SplitStyle},
    status_line::Style,
    theme::button_height,
};
use seeddesk_ui::appearance::{metric, text_pixels};

pub const DEFINITION: WidgetSource = widget_source!(Definition);
pub const LIST_SPLIT: WidgetSource = widget_source!(Definition);

pub const INITIAL_WIDTH: i32 = 960;
pub const INITIAL_HEIGHT: i32 = 600;

/// Initial divider position and minimum pane widths: keeps entry names readable on the left and
/// detail button labels legible on the right.
pub fn list_sizes() -> Sizes {
    Sizes::new(
        scaled_spacing(|s| s.page_startup_list_sizes),
        scaled_spacing(|s| s.page_startup_list_sizes_180),
        scaled_spacing(|s| s.page_startup_list_sizes_320),
    )
}

pub fn split(app: &App) -> Split {
    let margin = spacing(|s| s.page_startup_margin);
    let panes = Rect::new(
        margin,
        metric(16),
        (app.width - 2 * margin).max(0),
        pane_height(app),
    );
    app.list_split.layout(panes, 1, &SplitStyle::standard())
}

pub struct Control {
    pub target: Target,
    pub area: Rect,
    pub visible: Rect,
    pub label: String,
    pub look: Look,
}

fn push_control(
    result: &mut Vec<Control>,
    target: Target,
    area: Rect,
    viewport: Rect,
    label: impl Into<String>,
    look: Look,
) {
    let visible = area.intersect(viewport);
    if !visible.is_empty() {
        result.push(Control {
            target,
            area,
            visible,
            label: label.into(),
            look,
        });
    }
}

pub fn controls(app: &App) -> Vec<Control> {
    let mut result = Vec::new();
    let list = list_viewport(app);
    let row_area = |i: usize| {
        Rect::new(
            list.x,
            list.y + i as i32 * metric(36) - app.list_scroll.pixels(),
            list.width,
            metric(34),
        )
    };
    for (i, row) in app.view.rows.iter().enumerate() {
        push_control(
            &mut result,
            Target::Row(i),
            row_area(i),
            list,
            &row.name,
            Look::Plain,
        );
    }
    let row_count = app.view.rows.len();
    for (i, principal) in app.permission_principals().iter().enumerate() {
        push_control(
            &mut result,
            Target::PermissionRow(i),
            row_area(row_count + i),
            list,
            locale_format(
                "Background permissions: {app}",
                &[("app", principal.as_str())],
            ),
            Look::Plain,
        );
    }
    let window = Rect::new(0, 0, app.width, app.height);
    for (target, x, label) in [
        (Target::Refresh, app.width - 236, "Refresh"),
        (Target::Rescan, app.width - 124, "Rescan"),
    ] {
        push_control(
            &mut result,
            target,
            Rect::new(x, actions_top(app), 108, button_height()),
            window,
            locale_text(label),
            Look::Plain,
        );
    }
    if app.selected_background.is_none() && !app.view.rows.is_empty() {
        let details = detail_viewport(app);
        for (i, (target, label)) in [
            (Target::Once, "Start once across my desktops"),
            (Target::Separate, "Start separately in SeedDesk"),
            (Target::Disabled, "Disabled in SeedDesk"),
            (
                Target::DesktopTool,
                "Desktop tool: may see windows and copy the screen without asking",
            ),
            (
                Target::Start,
                if app.confirm.is_some() {
                    "Confirm: start another instance now"
                } else {
                    "Start now…"
                },
            ),
        ]
        .into_iter()
        .enumerate()
        {
            push_control(
                &mut result,
                target,
                Rect {
                    height: button_height(),
                    ..detail_area(app, 320 + i as i32 * 42, 34)
                },
                details,
                locale_text(label),
                Look::Plain,
            );
        }
    }
    result.extend(background_detail(app).controls);
    push_control(
        &mut result,
        Target::RetryOrderSave,
        retry_area(app),
        window,
        locale_text("Retry"),
        Look::Plain,
    );
    for pane in [ScrollPane::List, ScrollPane::Detail] {
        if let Some(bar) = scrollbar(app, pane) {
            let label = match pane {
                ScrollPane::List => "Startup entries scrollbar",
                ScrollPane::Detail => "Details scrollbar",
            };
            push_control(
                &mut result,
                Target::Scrollbar(pane),
                bar.track,
                window,
                locale_text(label),
                Look::Plain,
            );
        }
    }
    result
}

pub fn status_bar(app: &App) -> Rect {
    Rect::new(0, 0, app.width, app.height)
        .split_bottom(Style::document().height)
        .1
}

/// Room is kept from the first frame, so a failed save cannot move controls.
pub fn retry_area(app: &App) -> Rect {
    let kept = super::paint::status(app, status_bar(app)).kept;
    Rect::centred_in(kept, metric(80), kept.height.saturating_sub(metric(4)))
}

fn actions_top(app: &App) -> i32 {
    status_bar(app).y - metric(12) - button_height()
}

fn pane_height(app: &App) -> i32 {
    (actions_top(app) - metric(12) - metric(16)).max(1)
}

pub fn list_viewport(app: &App) -> Rect {
    let list = split(app).first;
    let trim = spacing(|s| {
        s.page_startup_scrollbar_gap + s.page_startup_scrollbar_width + s.page_startup_list_gap
    });
    Rect::new(list.x, list.y, (list.width - trim).max(1), list.height)
}

pub fn detail_viewport(app: &App) -> Rect {
    let details = split(app).second;
    let gap = spacing(|s| s.page_startup_detail_gap);
    let bar = spacing(|s| s.page_startup_scrollbar_gap + s.page_startup_scrollbar_width);
    Rect::new(
        details.x + gap,
        details.y,
        (details.width - gap - bar).max(1),
        details.height,
    )
}

pub fn viewport(app: &App, pane: ScrollPane) -> Rect {
    match pane {
        ScrollPane::List => list_viewport(app),
        ScrollPane::Detail => detail_viewport(app),
    }
}

pub fn extent(app: &App, pane: ScrollPane) -> Extent {
    match pane {
        ScrollPane::List => Extent::pixels(
            app.list_len() as i32 * metric(36),
            list_viewport(app).height,
        ),
        ScrollPane::Detail => {
            let viewport = detail_viewport(app);
            let ordinary = if app.selected_background.is_none() {
                entry_bottom(app.confirm.is_some(), app.choice_note().is_some()) - viewport.y
            } else {
                0
            };
            Extent::pixels(ordinary.max(background_detail(app).height), viewport.height)
        }
    }
}

pub fn detail_status_area(app: &App) -> Rect {
    detail_area(app, 114, 144).intersect(detail_viewport(app))
}

/// Where the selected entry's choice says it is being saved, or why it was
/// not: under its controls, and under the confirmation when that is shown.
pub fn choice_note_area(app: &App) -> Option<Rect> {
    app.choice_note()?;
    Some(detail_area(
        app,
        if app.confirm.is_some() { 638 } else { 528 },
        40,
    ))
}

/// What an entry's own details reach down to, unscrolled: its controls, the confirmation's words
/// and the note about its choice, whichever of them are shown.
fn entry_bottom(confirming: bool, noted: bool) -> i32 {
    metric(
        match (confirming, noted) {
            (false, false) => 522,
            (false, true) => 582,
            (true, false) => 632,
            (true, true) => 678,
        } - 64,
    )
}

pub fn detail_area(app: &App, y: i32, height: i32) -> Rect {
    let viewport = detail_viewport(app);
    Rect::new(
        viewport.x,
        metric(y - 64) - app.detail_scroll.pixels(),
        viewport.width,
        metric(height),
    )
}

pub fn scrollbar(app: &App, pane: ScrollPane) -> Option<Scrollbar> {
    let viewport = viewport(app, pane);
    let scroll = match pane {
        ScrollPane::List => app.list_scroll,
        ScrollPane::Detail => app.detail_scroll,
    };
    let extent = extent(app, pane);
    if !extent.scrolls() {
        return None;
    }
    let track = Rect::new(
        viewport.right() + spacing(|s| s.page_startup_scrollbar_gap),
        viewport.y,
        spacing(|s| s.page_startup_scrollbar_width),
        viewport.height,
    );
    let bar = scroll.bar(track, extent).inset(3);
    bar.is_shown().then_some(bar)
}

pub fn reorder_rows(app: &App) -> Vec<Rect> {
    let view = list_viewport(app);
    (0..app.view.rows.len())
        .map(|i| {
            Rect::new(
                view.x,
                view.y + i as i32 * metric(36) - app.list_scroll.pixels(),
                view.width,
                metric(36),
            )
        })
        .collect()
}

/// Measured words and shared wrapped buttons use one geometry for painting,
/// scrolling, point inspection and hit testing, in either interface language.
pub struct DetailWord {
    pub area: Rect,
    pub text: String,
}

pub struct BackgroundDetail {
    pub words: Vec<DetailWord>,
    pub controls: Vec<Control>,
    pub height: i32,
}

pub fn wrapped_label() -> WrappedLabel {
    WrappedLabel {
        top: metric(8),
        line_height: metric(19),
        lead: 0,
    }
}

pub fn background_button_style(look: Look) -> ButtonStyle {
    ButtonStyle {
        label_inset: metric(10),
        ..crate::theme::button(look, text_pixels(13.0))
    }
}

pub fn background_detail(app: &App) -> BackgroundDetail {
    let mut detail = BackgroundDetail {
        words: Vec::new(),
        controls: Vec::new(),
        height: 0,
    };
    let Some(panel) = app.background_panel() else {
        return detail;
    };
    let viewport = detail_viewport(app);
    let top = if app.selected_background.is_some() {
        viewport.y + metric(16)
    } else {
        // Room for the note is kept whether there is one or not: a save that is answered must not
        // move these buttons.
        entry_bottom(app.confirm.is_some(), true) + metric(10)
    };
    let mut y = top - app.detail_scroll.pixels();
    let mut paragraph = |words: &str| {
        for line in
            seeddesk_app_drawing::text::wrap(&app.text, words, viewport.width, text_pixels(13.0))
        {
            detail.words.push(DetailWord {
                area: Rect::new(viewport.x, y, viewport.width, metric(19)),
                text: line,
            });
            y += metric(19);
        }
        y += metric(10);
    };
    paragraph(locale_text("Background permissions"));
    paragraph(panel.principal.as_str());
    if !app.background_result.is_empty() {
        paragraph(app.background_result.text());
    }
    paragraph(&panel.permission_label);
    paragraph(locale_text(match panel.startup.as_ref() {
        Some(entry) if entry.enabled => "Managed login startup: enabled",
        Some(_) => "Managed login startup: disabled",
        None => "Managed login startup: none",
    }));
    if panel.owners.is_empty() {
        paragraph(locale_text("No current background requests are listed."));
    }
    for (i, owner) in panel.owners.iter().enumerate() {
        paragraph(&locale_format(
            "Background request {number}",
            &[("number", &(i + 1).to_string())],
        ));
        paragraph(&background::owner_permission_label(owner));
        if let Some(status) = &owner.status {
            paragraph(locale_text("Last app-reported status:"));
            // App-reported content remains opaque even when it resembles a catalog key.
            paragraph(&status.message);
        } else {
            paragraph(locale_text(
                "The app has not reported a status for this request.",
            ));
        }
    }
    for explanation in [
        &panel.status_explanation,
        &panel.cooperative_explanation,
        &panel.startup_explanation,
        &panel.forget_explanation,
    ] {
        paragraph(explanation);
    }
    for control in panel.controls {
        let style = background_button_style(control.look);
        let label = control.label.to_string();
        let height = (wrapped_label()
            .lines(&app.text, &label, viewport.width, &style)
            .len() as i32
            * metric(19)
            + metric(16))
        .max(button_height());
        let area = Rect::new(viewport.x, y, viewport.width, height);
        push_control(
            &mut detail.controls,
            Target::Background(control.target.action),
            area,
            viewport,
            label,
            control.look,
        );
        y += height + metric(10);
    }
    detail.height = y + app.detail_scroll.pixels() - viewport.y;
    detail
}
