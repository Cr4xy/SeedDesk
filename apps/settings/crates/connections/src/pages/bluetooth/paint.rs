//! Paints controls strictly inside boxes from [`crate::pages::bluetooth::layout`]; nothing is
//! measured twice because layout owns sizing and painter owns appearance.

use crate::pages::bluetooth::model::{
    DevicePresentation as _, KindPresentation as _, StatePresentation as _,
};
use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::looks;
use seeddesk_app_drawing::text::Align;
use seeddesk_app_drawing::widget_source;
use seeddesk_app_services::regional;
use seeddesk_app_widgets::controls::{
    button, check_box_square, styled_field_box, ButtonStyle, CheckBoxStyle, Look,
};
use seeddesk_app_widgets::status_line::{self, Line, StatusLine, Style};
use seeddesk_app_widgets::switch::{self, SwitchStyle};
use seeddesk_ui::appearance::skin;
use seeddesk_ui::ButtonState;

use crate::pages::bluetooth::app::{self, App, Target};
use crate::pages::bluetooth::geom::Rect;
use crate::pages::bluetooth::layout::{
    self, ActionsLayout, DeviceRowLayout, HeaderLayout, Layout, ListLayout, ToolbarLayout,
};
use crate::pages::bluetooth::model::{Device, State};
use crate::pages::bluetooth::theme;
use crate::pages::bluetooth::widget::WidgetSource;
use crate::service_locale::text as tr;

/// The window's own name, which is also the catalog's.
/// The first line of the header strip: the window's heading already names
/// the page, so the strip names what it is about.
pub const TITLE: &str = "Radio";
/// The words beside the switch that turns the radio on and off. Where its knob
/// stands says whether the radio is on, so the words name what it switches.
pub const POWER: &str = "Bluetooth";
/// The page's own outermost node for **Point at...**.
pub const PAGE: &str = "Bluetooth page";
pub const EMPTY_LIST: &str = "No devices yet";
pub const NOTHING_SELECTED: &str = "Choose a device";

pub const WINDOW_DRAW: WidgetSource = widget_source!(Draw);

pub fn frame(canvas: &mut Canvas, app: &App) {
    let layout = layout::compute(app);
    draw(canvas, app, &layout);
}

pub fn draw(canvas: &mut Canvas, app: &App, layout: &Layout) {
    canvas.clear(theme::role_background());
    header(canvas, app, &layout.header);
    toolbar(canvas, app, &layout.toolbar);
    list(canvas, app, &layout.list);
    actions(canvas, app, &layout.actions);
    status(app, layout.status).paint(canvas, &app.text);
    if let Some(forgetting) = &app.forgetting {
        forgetting.question.paint(canvas, &app.text);
    }
}

fn strip(canvas: &mut Canvas, area: Rect, fill: u32, bottom_divider: bool) {
    canvas.fill(area, fill);
    let y = if bottom_divider {
        area.bottom() - 1
    } else {
        area.y
    };
    canvas.fill(Rect::new(area.x, y, area.width, 1), theme::role_divider());
}

fn btn(canvas: &mut Canvas, app: &App, area: Rect, label: &str, look: Look, target: Target) {
    button(
        canvas,
        &app.text,
        area,
        label,
        &ButtonStyle::standard(look),
        state(app, target),
    );
}

fn busy(canvas: &mut Canvas, app: &App, target: Target, area: Rect) {
    if app.busy(target) && !area.is_empty() {
        canvas.spinner(area, theme::spinner_thickness(), app.phase, theme::accent());
    }
}

pub const HEADER_DRAW: WidgetSource = widget_source!(Draw);

fn header(canvas: &mut Canvas, app: &App, header: &HeaderLayout) {
    strip(canvas, header.area, theme::role_header(), true);
    btn(
        canvas,
        app,
        header.files,
        super::exchange::label(),
        Look::Plain,
        Target::Files,
    );
    let t = &app.text;
    t.heading().draw_in(
        canvas,
        header.title,
        Align::Left,
        tr(TITLE),
        theme::title_size(),
        theme::role_text_strong(),
    );
    t.draw_in(
        canvas,
        header.adapter,
        Align::Left,
        &adapter_line(app),
        theme::small_size(),
        theme::role_text_muted(),
    );
    if !header.next_adapter.is_empty() {
        btn(
            canvas,
            app,
            header.next_adapter,
            &next_adapter_label(app),
            Look::Plain,
            Target::Adapter,
        );
    }
    switch::switch(
        canvas,
        t,
        header.power,
        tr(POWER),
        app.powered(),
        state(app, Target::Power),
        &SwitchStyle::standard(),
    );
    busy(canvas, app, Target::Power, header.power_busy);
}

#[must_use]
pub fn adapter_line(app: &App) -> String {
    let Some(adapter) = app.adapter() else {
        return crate::service_locale::text(if app.adapter_missing() {
            "The selected Bluetooth adapter is unavailable."
        } else {
            "No adapter"
        })
        .to_owned();
    };
    if adapter.address.is_empty() {
        adapter.name.clone()
    } else {
        format!("{} \u{00b7} {}", adapter.name, adapter.address)
    }
}

#[must_use]
pub fn next_adapter_label(app: &App) -> String {
    let count = app.snapshot.adapters.len().max(1);
    let Some(at) = app.adapter_at().map(|at| at + 1) else {
        return crate::service_locale::text("Choose another Bluetooth adapter").to_owned();
    };
    crate::service_locale::format(
        "Radio {at} of {count}",
        &[
            ("at", &(at).to_string()),
            ("count", &(regional::integer(count)).to_string()),
        ],
    )
}

pub const TOOLBAR_DRAW: WidgetSource = widget_source!(Draw);

fn toolbar(canvas: &mut Canvas, app: &App, toolbar: &ToolbarLayout) {
    strip(canvas, toolbar.area, theme::role_toolbar(), true);
    let searching = app.searching();
    let look = if searching {
        Look::Primary
    } else {
        Look::Plain
    };
    btn(
        canvas,
        app,
        toolbar.search,
        app.search_label(),
        look,
        Target::Search,
    );
    // The mark turns beside the button that started the search rather than
    // inside it, so it never crowds a label whose length changes.
    if searching || app.busy(Target::Search) {
        canvas.spinner(
            toolbar.working,
            theme::spinner_thickness(),
            app.phase,
            theme::accent(),
        );
    }
    field(canvas, app, toolbar.filter, toolbar.filter_text);
    check(
        canvas,
        app,
        toolbar.unnamed_mark,
        toolbar.unnamed_label,
        tr(app::UNNAMED_LABEL),
        app.show_unnamed,
        state(app, Target::Unnamed),
    );
}

pub const ACTIONS_DRAW: WidgetSource = widget_source!(Draw);

fn actions(canvas: &mut Canvas, app: &App, actions: &ActionsLayout) {
    strip(canvas, actions.area, theme::role_toolbar(), false);
    btn(
        canvas,
        app,
        actions.connect,
        app.connect_label(),
        Look::Primary,
        Target::Connect,
    );
    busy(canvas, app, Target::Connect, actions.connect_busy);
    btn(
        canvas,
        app,
        actions.remember,
        tr("Remember"),
        Look::Plain,
        Target::Remember,
    );
    btn(
        canvas,
        app,
        actions.forget,
        tr("Forget"),
        Look::Danger,
        Target::Forget,
    );
    let trusted = app.selection().is_some_and(|device| app.trusted(device));
    check(
        canvas,
        app,
        actions.trust_mark,
        actions.trust_label,
        tr(app::TRUST_LABEL),
        trusted,
        state(app, Target::Trust),
    );
    busy(canvas, app, Target::Trust, actions.trust_busy);
    let (about, colour) = match app.selection() {
        Some(device) => (device.display_name(), theme::role_text()),
        None => (tr(NOTHING_SELECTED), theme::role_text_muted()),
    };
    app.text.draw_in(
        canvas,
        actions.about,
        Align::Right,
        about,
        theme::text_size(),
        colour,
    );
}

#[must_use]
pub fn status(app: &App, area: Rect) -> StatusLine {
    status_line::lay_out(&app.text, area, Line::new(app.status()), &Style::document())
}

pub const LIST_DRAW: WidgetSource = widget_source!(Draw);

fn list(canvas: &mut Canvas, app: &App, list: &ListLayout) {
    let card = looks::widget()
        .rest(looks::colour(theme::role_card()))
        .edge(1, looks::colour(theme::role_card_edge()))
        .corners(looks::rounded(theme::role_card_radius()));
    looks::paint(canvas, 1.0, |canvas, theme| {
        skin::card(
            canvas,
            theme,
            looks::area(list.area),
            &card,
            skin::State::REST,
        );
    });
    if list.rows.is_empty() && list.headings.is_empty() {
        app.text.draw_in(
            canvas,
            list.note,
            Align::Centre,
            crate::service_locale::text(EMPTY_LIST),
            theme::text_size(),
            theme::role_text_muted(),
        );
        return;
    }
    let entries = app.entries();
    canvas.clipped(list.rows_area, |canvas| {
        for heading in &list.headings {
            app.text.draw_in(
                canvas,
                heading.label,
                Align::Left,
                heading.state.heading(),
                theme::small_size(),
                theme::role_section(),
            );
        }
        for placed in &list.rows {
            let Some(entry) = entries.get(placed.at) else {
                continue;
            };
            row(canvas, app, entry.device, entry.gone, placed);
        }
    });
    list.bar
        .paint(canvas, seeddesk_app_widgets::scrollbar::Look::standard());
}

/// Widget source for a device row; a device with `gone == true` (disappeared while the list is held
/// still) is drawn faded in its old place.
pub const ROW_DRAW: WidgetSource = widget_source!(Draw);

fn row(canvas: &mut Canvas, app: &App, device: &Device, gone: bool, placed: &DeviceRowLayout) {
    let _control = seeddesk_app_drawing::shown_text::control();
    let selected = app.selected.as_deref() == Some(device.path.as_str());
    let state = state(app, Target::Row(placed.at));
    let lit = looks::widget()
        .selected(looks::colour(theme::row_selected()))
        .hover(looks::colour(theme::role_row_hovered()));
    looks::paint(canvas, 1.0, |canvas, theme| {
        skin::card(
            canvas,
            theme,
            looks::area(placed.area),
            &lit,
            skin::State::REST
                .selected(selected)
                .hovered(matches!(state, ButtonState::Hovered | ButtonState::Pressed))
                .pressed(state == ButtonState::Pressed),
        );
    });
    canvas.fill(
        Rect::new(
            placed.area.x,
            placed.area.bottom() - 1,
            placed.area.width,
            1,
        ),
        theme::role_row_edge(),
    );
    canvas.fill_rounded(
        placed.mark,
        theme::mark_size() / 2,
        match device.state() {
            _ if gone => theme::role_mark_nearby(),
            State::Connected => theme::mark_connected(),
            State::Remembered => theme::role_mark_remembered(),
            State::Nearby => theme::role_mark_nearby(),
        },
    );
    let t = &app.text;
    let name_colour = if device.named && !gone {
        theme::role_text_strong()
    } else {
        theme::role_text_muted()
    };
    t.draw_in(
        canvas,
        placed.name,
        Align::Left,
        device.display_name(),
        theme::name_size(),
        name_colour,
    );
    t.draw_in(
        canvas,
        placed.detail,
        Align::Left,
        &detail_line(device),
        theme::small_size(),
        theme::role_text_muted(),
    );
    if let Some(battery) = device.battery.filter(|_| !gone) {
        let colour = match battery {
            0..=14 => theme::role_battery_empty(),
            15..=29 => theme::role_battery_low(),
            _ => theme::role_battery_good(),
        };
        let label = format!("{}%", regional::integer(battery));
        t.draw_in(
            canvas,
            placed.battery,
            Align::Right,
            &label,
            theme::small_size(),
            colour,
        );
    }
    let state_colour = if device.connected && !gone {
        theme::accent()
    } else {
        theme::role_text_muted()
    };
    t.draw_in(
        canvas,
        placed.state,
        Align::Right,
        device.state().word(),
        theme::small_size(),
        state_colour,
    );
    if !gone {
        signal(canvas, device, placed.signal);
    }
}

#[must_use]
pub fn detail_line(device: &Device) -> String {
    let mut parts = Vec::new();
    if let Some(word) = device.kind.word() {
        parts.push(word.to_owned());
    }
    if device.named && !device.address.is_empty() {
        parts.push(device.address.clone());
    }
    parts.push(device.reach_word().to_owned());
    parts.join(" \u{00b7} ")
}

pub const SIGNAL_DRAW: WidgetSource = widget_source!(Draw);

fn signal(canvas: &mut Canvas, device: &Device, area: Rect) {
    if area.is_empty() {
        return;
    }
    let reached = device.bars().unwrap_or(0);
    let gap = 2;
    let width = ((area.width - gap * (theme::SIGNAL_BARS - 1)) / theme::SIGNAL_BARS).max(1);
    for bar in 0..theme::SIGNAL_BARS {
        let height = (area.height * (bar + 1) / theme::SIGNAL_BARS).max(2);
        canvas.fill(
            Rect::new(
                area.x + bar * (width + gap),
                area.bottom() - height,
                width,
                height,
            ),
            if device.signal.is_some() && bar < reached {
                theme::role_signal_on()
            } else {
                theme::role_signal_off()
            },
        );
    }
}

#[must_use]
pub fn state(app: &App, target: Target) -> ButtonState {
    app.pressing
        .state(&target, app.hovered.as_ref(), app.enabled(target))
}

pub const BUTTON_DRAW: WidgetSource = widget_source!(Draw);

pub const CHECK_DRAW: WidgetSource = widget_source!(Draw);

fn check(
    canvas: &mut Canvas,
    app: &App,
    mark: Rect,
    label: Rect,
    words: &str,
    ticked: bool,
    state: ButtonState,
) {
    let _control = seeddesk_app_drawing::shown_text::control();
    let style = CheckBoxStyle::standard();
    check_box_square(canvas, mark, ticked, state, &style);
    app.text.draw_in(
        canvas,
        label,
        Align::Left,
        words,
        theme::text_size(),
        if state == ButtonState::Disabled {
            style.disabled_label
        } else {
            style.label
        },
    );
}

pub const FIELD_DRAW: WidgetSource = widget_source!(Draw);

fn field(canvas: &mut Canvas, app: &App, area: Rect, inner: Rect) {
    // The filter wears the focus colour, and shows its caret, for as long as
    // it is filtering anything.
    styled_field_box(
        canvas,
        &app.text,
        area,
        inner,
        &app.filter,
        !app.filter.is_empty(),
        crate::service_locale::text(app::FILTER_HINT),
        &theme::field(),
    );
}

#[cfg(test)]
mod tests {
    use super::{adapter_line, detail_line, draw, frame, next_adapter_label, EMPTY_LIST};
    use crate::pages::bluetooth::app::{App, Target};
    use crate::pages::bluetooth::{fixture, layout, theme};
    use seeddesk_app_widgets::status_line::Style;
    use seeddesk_app_widgets::tabs::DOCUMENT_GROUND;
    use seeddesk_settings_ui::test_support::{Frame, PLAIN};

    fn render(app: &App) -> Frame {
        Frame::render(app.width, app.height, 1, |canvas| frame(canvas, app))
            .with_keep(seeddesk_app_media::frame_png::keep)
    }

    #[test]
    fn a_whole_window_is_drawn_without_reaching_past_the_buffer() {
        let app = fixture::app();
        let frame = render(&app);
        assert_eq!(frame.pixel(0, 0), theme::role_header());
        assert_eq!(
            Some(frame.pixel(app.width - 1, app.height - 1)),
            Style::document().ground,
            "the line along the bottom reaches the corner"
        );
    }

    /// Every strip of the window has something in it. A strip laid out and
    /// never painted would still pass every layout test there is.
    #[test]
    fn every_strip_has_something_drawn_in_it() {
        let app = fixture::app();
        let frame = render(&app);
        let layout = layout::compute(&app);
        assert!(frame.anything_in(layout.header.title, theme::role_header()));
        assert!(frame.anything_in(layout.toolbar.search, theme::role_toolbar()));
        assert!(frame.anything_in(layout.toolbar.filter, theme::role_toolbar()));
        assert!(frame.anything_in(layout.list.rows[0].area, theme::role_card()));
        assert!(frame.anything_in(layout.actions.connect, theme::role_toolbar()));
        let status = super::status(&app, layout.status);
        // Below the divider, so it is the words that are found there.
        assert!(frame.anything_in(status.message.inset_xy(0, 2), DOCUMENT_GROUND));
    }

    #[test]
    fn the_selected_row_is_marked_out_from_the_rest() {
        let mut app = fixture::app();
        let row = layout::compute(&app).list.rows[0].area;
        let (x, y) = (row.x + 2, row.centre_y());
        assert_eq!(render(&app).pixel(x, y), theme::role_card());
        app.selected = Some(fixture::HEADSET.to_owned());
        assert_eq!(render(&app).pixel(x, y), theme::row_selected());
    }

    #[test]
    fn an_empty_list_says_so_instead_of_showing_nothing() {
        let mut app = fixture::app();
        app.key(
            seeddesk_app_widgets::keys::Key::Character,
            PLAIN,
            Some("nothing matches this"),
        );
        let layout = layout::compute(&app);
        assert!(layout.list.rows.is_empty());
        assert!(render(&app).anything_in(layout.list.note, theme::role_card()));
        assert!(!EMPTY_LIST.is_empty());
    }

    /// A window that is drawn while the pointer is on a control has to draw
    /// that control differently, or the hover the shared cursor promises is
    /// not on the window.
    #[test]
    fn a_hovered_button_is_drawn_differently_from_a_resting_one() {
        let mut app = fixture::app();
        let search = layout::compute(&app).toolbar.search;
        let (px, py) = (search.x + 4, search.centre_y());
        let resting = render(&app).pixel(px, py);
        let (x, y) = fixture::centre_of(&app, Target::Search);
        app.pointer_moved(x, y);
        assert_ne!(render(&app).pixel(px, py), resting);
    }

    #[test]
    fn a_row_says_what_the_device_is_and_where_it_is() {
        let app = fixture::app();
        let line = detail_line(app.snapshot.device(fixture::HEADSET).expect("the headset"));
        assert!(
            line.contains("Headphones") && line.contains("11:22:33:44:55:66"),
            "{line}"
        );
        assert!(
            line.ends_with("connected") && !line.contains("not heard from"),
            "a connected headset is right here: {line}"
        );
        let mouse = detail_line(app.snapshot.device(fixture::MOUSE).expect("the mouse"));
        assert!(mouse.contains("close"), "{mouse}");
        // A device with no name has its address as its name already, so the
        // line under it does not say the address a second time.
        let unnamed = app.snapshot.device(fixture::UNNAMED).expect("the unnamed");
        assert!(!detail_line(unnamed).contains("4C:87:5D"));
    }

    #[test]
    fn the_header_says_which_radio_the_window_is_about() {
        let mut app = fixture::app();
        assert_eq!(
            adapter_line(&app),
            "seed-desktop \u{00b7} AA:BB:CC:DD:EE:FF"
        );
        assert_eq!(next_adapter_label(&app), "Radio 1 of 1");
        fixture::add_second_adapter(&mut app, "");
        app.next_adapter();
        assert_eq!(next_adapter_label(&app), "Radio 2 of 2");
        assert_eq!(adapter_line(&App::new(fixture::text())), "No adapter");
    }

    #[test]
    fn every_size_and_scale_draws_without_falling_over() {
        let mut app = fixture::crowded(60);
        for (width, height, scale) in [(700, 400, 1), (900, 600, 2), (1600, 1100, 1)] {
            app.resized(width, height);
            app.scroll = seeddesk_app_widgets::scroll_view::ScrollView::at(500);
            let layout = layout::compute(&app);
            let _ = Frame::render(width * scale, height * scale, scale, |canvas| {
                draw(canvas, &app, &layout);
            });
        }
    }
}
