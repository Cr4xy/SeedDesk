//! Painters draw strictly into boxes decided by [`super::layout`]; each `WidgetSource` const marks
//! the line reported by **Point at...** (except the throughput graph, which uses the shared chart's
//! painters).

use crate::service_locale as loc;
use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::looks;
use seeddesk_app_drawing::text::{wrap_lines, Align};
use seeddesk_app_drawing::widget_source;
use seeddesk_app_widgets::controls::{self, button, Look};
use seeddesk_app_widgets::dialog;
use seeddesk_app_widgets::scrollbar;
use seeddesk_app_widgets::split_pane::SplitStyle;
use seeddesk_app_widgets::status_line::{self, Line, StatusLine, Style};
use seeddesk_app_widgets::switch::{self, SwitchStyle};
use seeddesk_ui::appearance::skin;

use super::app::{App, Focus, Target};
use super::geom::Rect;
use super::layout::{self, Graph, Layout, NetworkRow, Networks, Sheet, Switch};
use super::model::{Device, Reach, State};
use super::sheets::Kind;
use super::widget::WidgetSource;
use super::{configuration_ui, format, sheets, theme, ui};

pub const WINDOW_DRAW: WidgetSource = widget_source!(Draw);
pub const TOOLBAR_DRAW: WidgetSource = widget_source!(Draw);
pub const BUTTON_DRAW: WidgetSource = widget_source!(Draw);
pub const SIDEBAR_DRAW: WidgetSource = widget_source!(Draw);
pub const DEVICE_ROW_DRAW: WidgetSource = widget_source!(Draw);
pub const HEADING_DRAW: WidgetSource = widget_source!(Draw);
pub const DETAIL_EMPTY_DRAW: WidgetSource = widget_source!(Draw);
pub const FACTS_DRAW: WidgetSource = widget_source!(Draw);
pub const NETWORKS_DRAW: WidgetSource = widget_source!(Draw);
pub const NETWORK_ROW_DRAW: WidgetSource = widget_source!(Draw);
pub const BARS_DRAW: WidgetSource = widget_source!(Draw);
pub const LOCK_DRAW: WidgetSource = widget_source!(Draw);
pub const SCROLLBAR_DRAW: WidgetSource = widget_source!(Draw);
/// Where the passphrase sheet is drawn.
pub const SHEET_DRAW: WidgetSource = widget_source!(Draw);
/// Where what is typed into the passphrase box is drawn.
pub const FIELD_DRAW: WidgetSource = widget_source!(Draw);

pub fn frame(canvas: &mut Canvas, app: &App) {
    let layout = layout::compute(app);
    canvas.clear(theme::role_background());
    toolbar(canvas, app, &layout);
    sidebar(canvas, app, &layout);
    detail(canvas, app, &layout);
    status(app, layout.status).paint(canvas, &app.text);
    layout
        .split
        .paint(canvas, app.sidebar_split.look(), &SplitStyle::standard());
    if app.enterprise.is_none() && layout.sheet.is_none() && layout.panel.is_none() {
        for rect in &layout.inactive {
            canvas.fill_blended(*rect, theme::role_background(), 0.55);
        }
    }
    if let Some(sheet) = &layout.sheet {
        sheet_over(canvas, app, sheet);
    }
    if let Some(panel) = &layout.panel {
        sheets::paint(canvas, app, panel);
    }
}

fn toolbar(canvas: &mut Canvas, app: &App, layout: &Layout) {
    let bar = &layout.toolbar;
    canvas.fill(bar.area, theme::role_chrome());
    canvas.fill(
        Rect::new(bar.area.x, bar.area.bottom() - 1, bar.area.width, 1),
        theme::role_divider(),
    );
    switch(canvas, app, &bar.networking, Target::Networking);
    if let Some(radio) = &bar.wireless {
        switch(canvas, app, radio, Target::Wireless);
    }
    // The reach is a button that opens the Connectivity sheet, its words
    // still in the colour of what the machine reaches.
    let _control = seeddesk_app_drawing::shown_text::control();
    let mut d = ui::Draw(canvas, &app.text);
    d.plain(
        bar.reach,
        "",
        app.button_state(Target::Open(Kind::Connectivity)),
    );
    d.text(
        bar.reach.inset_xy(theme::margin(), 0),
        &bar.reach_text,
        theme::text_size(),
        reach_colour(app),
    );
    d.plain(
        bar.radios,
        loc::text("Airplane mode…"),
        app.button_state(Target::Open(Kind::Radios)),
    );
    d.plain(
        bar.refresh,
        loc::text("Refresh"),
        app.button_state(Target::Refresh),
    );
    let configure = app.configuration.catalog().text(configuration_ui::TITLE);
    d.plain(
        bar.configure,
        &configure,
        app.button_state(Target::Configure),
    );
}

fn switch(canvas: &mut Canvas, app: &App, sw: &Switch, target: Target) {
    switch::switch(
        canvas,
        &app.text,
        sw.area,
        sw.caption,
        sw.on,
        app.button_state(target),
        &SwitchStyle::standard(),
    );
}

fn reach_colour(app: &App) -> u32 {
    if !app.networking() {
        return theme::role_text_muted();
    }
    match app.machine.reach {
        Reach::Full => theme::role_connected(),
        Reach::Portal | Reach::Limited => theme::role_limited(),
        Reach::Unknown if app.machine.is_online() => theme::role_connected(),
        Reach::None | Reach::Unknown => theme::role_text_muted(),
    }
}

fn sidebar(canvas: &mut Canvas, app: &App, layout: &Layout) {
    let side = &layout.sidebar;
    canvas.fill(side.area, theme::role_sidebar());
    let mut d = ui::Draw(canvas, &app.text);
    d.text(
        side.heading,
        loc::text("Devices"),
        theme::small_size(),
        theme::role_text_muted(),
    );
    if app.devices().next().is_none() {
        d.aligned(
            side.empty,
            Align::Centre,
            loc::text("No network devices"),
            theme::text_size(),
            theme::role_text_muted(),
        );
        return;
    }
    let hovered = app.hovered();
    d.0.clipped(side.viewport, |canvas| {
        for row in &side.rows {
            let _control = seeddesk_app_drawing::shown_text::control();
            let selected = row.index == app.selected_index();
            let pointed = hovered == Some(Target::Device(row.index));
            let face = if selected {
                theme::row_selected()
            } else if pointed {
                theme::role_row_hovered()
            } else {
                theme::role_sidebar()
            };
            let state = skin::State::REST
                .selected(selected)
                .hovered(pointed)
                .focused(selected && app.focus == Focus::Devices);
            plate(canvas, row.area, face, state);
            if let Some(device) = app.devices().nth(row.index) {
                canvas.fill_rounded(
                    row.mark,
                    seeddesk_app_widgets::theme::role_small_radius(),
                    state_colour(app, device),
                );
            }
            let title_colour = if selected {
                theme::role_text_strong()
            } else {
                theme::role_text()
            };
            let mut d = ui::Draw(canvas, &app.text);
            d.text(row.title, &row.title_text, theme::text_size(), title_colour);
            d.text(
                row.detail,
                &row.detail_text,
                theme::small_size(),
                theme::role_text_muted(),
            );
        }
    });
    side.bar.paint(canvas, scrollbar::Look::standard());
}

fn state_colour(app: &App, device: &Device) -> u32 {
    match device.state {
        State::Connected
            if device.is_default_route()
                && matches!(app.machine.reach, Reach::Limited | Reach::Portal) =>
        {
            theme::role_limited()
        }
        State::Connected => theme::role_connected(),
        State::Connecting | State::NeedsAuthentication | State::Disconnecting => {
            theme::role_connecting()
        }
        State::Failed => theme::role_failed(),
        State::Unmanaged => theme::role_unmanaged(),
        State::Unknown | State::Unavailable | State::Disconnected => theme::role_idle(),
    }
}

fn detail(canvas: &mut Canvas, app: &App, layout: &Layout) {
    let pane = &layout.detail;
    let Some(device) = app.selected_device() else {
        ui::Draw(canvas, &app.text).aligned(
            pane.empty,
            Align::Centre,
            loc::text("This machine has no network device to show"),
            theme::text_size(),
            theme::role_text_muted(),
        );
        return;
    };
    app.text.heading().draw_in(
        canvas,
        pane.heading,
        Align::Left,
        &pane.heading_text,
        theme::title_size(),
        theme::role_text_strong(),
    );
    let mut d = ui::Draw(canvas, &app.text);
    d.text(
        pane.subtitle,
        &pane.subtitle_text,
        theme::text_size(),
        state_colour(app, device),
    );
    for action in &pane.actions {
        let look = if action.primary {
            Look::Primary
        } else {
            Look::Plain
        };
        d.button(
            action.area,
            action.label,
            look,
            false,
            app.button_state(Target::Action(action.action)),
        );
    }
    let panel = looks::widget()
        .rest(looks::colour(theme::role_panel()))
        .corners(looks::rounded(theme::role_radius()));
    looks::paint(d.0, 1.0, |canvas, theme| {
        skin::card(
            canvas,
            theme,
            looks::area(pane.facts_panel),
            &panel,
            skin::State::REST,
        );
    });
    for fact in &pane.facts {
        d.text(
            fact.label,
            fact.name,
            theme::small_size(),
            theme::role_text_muted(),
        );
        d.text(
            fact.reading,
            &fact.value,
            theme::small_size(),
            theme::role_text(),
        );
    }
    if let Some(plot) = &pane.graph {
        graph(d.0, app, plot);
    }
    if let Some(list) = &pane.networks {
        networks(d.0, app, list);
    }
}

fn graph(canvas: &mut Canvas, app: &App, graph: &Graph) {
    graph
        .chart
        .paint(canvas, &app.text, Some(loc::text(layout::GRAPH_TITLE)));
    let series = graph.series();
    graph
        .legend
        .paint(canvas, &app.text, &series.map(|s| s.colour), None, |c| c);
    if graph.is_empty() {
        graph
            .chart
            .paint_empty(canvas, &app.text, loc::text(layout::GRAPH_EMPTY));
        return;
    }
    for one in &series {
        graph.chart.paint_series(canvas, one);
    }
}

fn networks(canvas: &mut Canvas, app: &App, list: &Networks) {
    let mut d = ui::Draw(canvas, &app.text);
    d.text(
        list.heading,
        &list.heading_text,
        theme::small_size(),
        theme::role_text_muted(),
    );
    if list.rows.is_empty() {
        d.aligned(
            list.empty,
            Align::Centre,
            list.empty_text,
            theme::text_size(),
            theme::role_text_muted(),
        );
        return;
    }
    let hovered = app.hovered();
    d.0.clipped(list.list, |canvas| {
        for row in &list.rows {
            network_row(canvas, app, row, hovered);
        }
    });
    list.bar.paint(canvas, scrollbar::Look::standard());
}

/// A row of a list lit in `face`, and while the keys are on it
/// (`state.focused`) the same row again inside the focus edge, which has
/// always been laid over the row rather than instead of it.
fn plate(canvas: &mut Canvas, area: Rect, face: u32, state: skin::State) {
    let plate = looks::widget()
        .rest(looks::colour(face))
        .corners(looks::rounded(theme::role_radius()));
    let edged = plate.edge(1, looks::colour(theme::row_focused()));
    looks::paint(canvas, 1.0, |canvas, theme| {
        skin::card(canvas, theme, looks::area(area), &plate, state);
        if state.focused {
            skin::card(canvas, theme, looks::area(area), &edged, state);
        }
    });
}

fn network_row(canvas: &mut Canvas, app: &App, row: &NetworkRow, hovered: Option<Target>) {
    let _control = seeddesk_app_drawing::shown_text::control();
    let cursor = app.focus == Focus::Networks && app.network_cursor == row.index;
    let pointed = hovered == Some(Target::Network(row.index));
    let face = if row.joined {
        theme::row_selected()
    } else if pointed {
        theme::role_row_hovered()
    } else {
        theme::role_background()
    };
    let state = skin::State::REST
        .selected(row.joined)
        .hovered(pointed)
        .focused(cursor);
    plate(canvas, row.area, face, state);
    let strength = app
        .selected_device()
        .and_then(|d| d.networks.get(row.index))
        .map_or(0, |n| n.strength);
    bars(canvas, row.bars, strength, row.joined);
    if let Some(lock) = row.lock {
        canvas.padlock(lock, theme::role_locked());
    }
    let name_colour = if row.joined {
        theme::role_text_strong()
    } else {
        theme::role_text()
    };
    let mut d = ui::Draw(canvas, &app.text);
    d.text(row.name, &row.name_text, theme::text_size(), name_colour);
    d.text(
        row.detail,
        &row.detail_text,
        theme::small_size(),
        theme::role_text_muted(),
    );
    if let Some(edit) = row.edit {
        d.plain(
            edit,
            loc::text("Edit"),
            app.button_state(Target::EditEnterprise(row.index)),
        );
    }
    if let Some(forget) = row.forget {
        button(
            d.0,
            d.1,
            forget,
            loc::text("Forget"),
            &crate::theme::button(Look::Plain, theme::small_size()),
            app.button_state(Target::Forget(row.index)),
        );
    }
}

fn bars(canvas: &mut Canvas, area: Rect, strength: u8, joined: bool) {
    let lit = format::bars(strength);
    let (width, gap) = (3, 2);
    for index in 0..4 {
        let height = 5 + index * 4;
        let bar = Rect::new(
            area.x + index * (width + gap),
            area.bottom() - height - 4,
            width,
            height,
        );
        let colour = if index >= lit {
            theme::role_bar_unlit()
        } else if joined {
            theme::role_connected()
        } else {
            theme::role_text()
        };
        canvas.fill(bar, colour);
    }
}

#[must_use]
pub fn status(app: &App, area: Rect) -> StatusLine {
    status_line::lay_out(&app.text, area, Line::new(app.status()), &Style::document())
}

fn sheet_over(canvas: &mut Canvas, app: &App, sheet: &Sheet) {
    let mut answers = layout::sheet_answers(app.enabled(Target::SheetJoin));
    if sheet.pending {
        answers[1] = dialog::Button::primary(loc::text("Joining…")).enabled(false);
    }
    dialog::paint(
        canvas,
        &app.text,
        &sheet.frame,
        &layout::sheet_spec(sheet, &answers),
        &dialog::DialogStyle::standard(),
        |i| {
            app.button_state(if i == 0 {
                Target::SheetCancel
            } else {
                Target::SheetJoin
            })
        },
    );
    let focused = app.focus == Focus::Passphrase;
    match &app.sheet {
        Some(open) => controls::styled_field_box(
            canvas,
            &app.text,
            sheet.field,
            sheet.text,
            &open.field,
            focused,
            "",
            &theme::field(),
        ),
        None => controls::field_frame(canvas, sheet.field, &theme::field(), focused, false, 1.0),
    }
    let mut d = ui::Draw(canvas, &app.text);
    d.plain(
        sheet.show,
        sheet.show_label,
        app.button_state(Target::SheetShow),
    );
    let lines = wrap_lines(
        d.1,
        &sheet.status_text,
        sheet.status.width,
        theme::text_size(),
        3,
    );
    d.lines(
        sheet.status,
        theme::line_height(),
        &lines,
        theme::text_size(),
        theme::role_text(),
    );
}

#[cfg(test)]
mod tests {
    use super::frame;
    use crate::pages::network::app::{App, Target};
    use crate::pages::network::fixture;
    use crate::pages::network::geom::Rect;
    use crate::pages::network::layout::{self, Graph};
    use crate::pages::network::model::{Machine, Reach, State};
    use crate::pages::network::theme;
    use seeddesk_app_widgets::chart::series;
    use seeddesk_app_widgets::controls::{ButtonStyle, Look};
    use seeddesk_app_widgets::status_line::{Style, Tone};
    use seeddesk_app_widgets::tabs::DOCUMENT_GROUND;
    use seeddesk_settings_ui::test_support::Frame;
    use seeddesk_ui::ButtonState;

    fn render(app: &App) -> Frame {
        let (width, height) = app.size();
        Frame::render(width, height, 1, |canvas| frame(canvas, app))
            .with_keep(seeddesk_app_media::frame_png::keep)
    }

    fn window() -> App {
        fixture::window()
    }

    fn window_with(edit: impl FnOnce(&mut Machine)) -> App {
        let mut app = App::for_test();
        let mut machine = fixture::described();
        edit(&mut machine);
        app.describe(machine, 0);
        app.resize(theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT);
        app
    }

    #[test]
    fn every_pixel_of_the_window_is_painted_over() {
        let app = window();
        let painted = render(&app);
        let (w, h) = app.size();
        for (x, y) in [
            (0, 0),
            (w - 1, 0),
            (0, h - 1),
            (w - 1, h - 1),
            (w / 2, h / 2),
        ] {
            assert_eq!(
                painted.pixel(x, y) & 0xff00_0000,
                0xff00_0000,
                "({x}, {y}) is see-through"
            );
        }
    }

    #[test]
    fn a_connected_device_wears_the_connected_colour_in_the_sidebar() {
        let app = window();
        let layout = layout::compute(&app);
        let painted = render(&app);
        assert!(
            painted.holds(layout.sidebar.rows[0].mark, theme::role_connected()),
            "the wireless device is up"
        );
        assert!(
            painted.holds(layout.sidebar.rows[1].mark, theme::role_idle()),
            "the wired socket is not"
        );
    }

    #[test]
    fn a_device_that_failed_is_drawn_in_the_colour_of_a_failure() {
        let app = window_with(|m| m.devices[1].state = State::Failed);
        let layout = layout::compute(&app);
        assert!(render(&app).holds(layout.sidebar.rows[1].mark, theme::role_failed()));
    }

    #[test]
    fn a_network_that_reaches_nothing_is_drawn_as_a_warning_rather_than_as_up() {
        let app = window_with(|m| m.reach = Reach::Limited);
        let layout = layout::compute(&app);
        let painted = render(&app);
        assert!(painted.holds(layout.sidebar.rows[0].mark, theme::role_limited()));
        assert!(painted.holds(layout.toolbar.reach, theme::role_limited()));
    }

    #[test]
    fn a_button_that_would_do_nothing_is_drawn_as_a_dead_one() {
        let app = window();
        let layout = layout::compute(&app);
        let connect = &layout.detail.actions[0];
        assert!(!connect.enabled, "it is already connected");
        let painted = render(&app);
        let disabled = ButtonStyle::standard(Look::Plain)
            .palette
            .face(ButtonState::Disabled);
        assert!(painted.holds(connect.area, disabled));
        assert!(!painted.holds(layout.detail.actions[1].area, disabled));
    }

    #[test]
    fn the_button_under_the_pointer_wears_the_shared_hover_tint() {
        let mut app = window();
        let refresh = layout::compute(&app).toolbar.refresh;
        let idle = ButtonStyle::standard(Look::Plain)
            .palette
            .face(ButtonState::Idle);
        assert!(render(&app).holds(refresh, idle));
        app.pointer_moved(
            f64::from(refresh.x + refresh.width / 2),
            f64::from(refresh.centre_y()),
        );
        assert_eq!(app.hovered(), Some(Target::Refresh));
        assert!(
            render(&app).holds(refresh, seeddesk_ui::hover_tint_argb(idle)),
            "SeedDesk's own tint, rather than a colour this app invented"
        );
    }

    #[test]
    fn the_sheet_dims_the_window_behind_it() {
        let mut app = window();
        let plain = render(&app);
        app.activate(Target::Network(1));
        let over = render(&app);
        let corner = (8, theme::toolbar_height() + 8);
        assert_ne!(
            plain.pixel(corner.0, corner.1),
            over.pixel(corner.0, corner.1),
            "the window behind the sheet is dimmed"
        );
        let sheet = layout::compute(&app).sheet.expect("the sheet");
        assert!(over.holds(sheet.area(), seeddesk_app_widgets::theme::role_dialog()));
    }

    #[test]
    fn the_line_at_the_bottom_stands_on_the_document_ground_in_the_colour_of_its_tone() {
        let mut app = window();
        let status_area = layout::compute(&app).status;
        let quiet = super::status(&app, status_area);
        let painted = render(&app);
        assert_eq!(
            Some(painted.pixel(status_area.x + 1, status_area.bottom() - 1)),
            Style::document().ground,
            "the bar reaches the window's bottom edge"
        );
        // Below the divider, so it is the words that are found there.
        assert!(painted.holds(quiet.message.inset_xy(0, 2), DOCUMENT_GROUND));
        assert!(painted.holds(quiet.message, Style::document().inks.of(Tone::Quiet)));

        app.refused("Could not join that network: it went away");
        let trouble = super::status(&app, status_area);
        let painted = render(&app);
        assert!(painted.holds(trouble.message, Style::document().inks.of(Tone::Trouble)));
        assert!(!painted.holds(trouble.message, Style::document().inks.of(Tone::Quiet)));
    }

    #[test]
    fn a_window_with_nothing_described_to_it_still_paints() {
        let app = App::for_test();
        assert_eq!(render(&app).pixel(4, 4) & 0xff00_0000, 0xff00_0000);
    }

    fn carrying() -> (App, Graph) {
        let app = fixture::carrying();
        let graph = layout::compute(&app)
            .detail
            .graph
            .expect("the throughput graph");
        (app, graph)
    }

    fn column(graph: &Graph, reading: usize) -> Rect {
        let chart = &graph.chart;
        let x = chart.x.place(reading as f64 + 0.5).round() as i32;
        Rect::new(x, chart.plot.y, 1, chart.plot.height)
    }

    #[test]
    fn a_column_of_the_graph_is_its_share_of_the_tallest_one() {
        let (app, graph) = carrying();
        let plot = graph.chart.plot;
        assert_eq!(
            graph.received.len(),
            fixture::CARRIED.len(),
            "a column for every second between two readings"
        );
        assert_eq!(graph.ceiling, 4_000.0, "the fastest either way has been");
        let painted = render(&app);
        let came_in = |r: usize| painted.count(column(&graph, r), theme::role_graph_in());
        let went_out = |r: usize| painted.count(column(&graph, r), theme::role_graph_out());

        // 4000 in and 1000 out: the fastest there has been stands the whole
        // height of the plot, and what went out is a mark across it a
        // quarter of the way up rather than a second bar.
        assert_eq!(came_in(0) + went_out(0), plot.height);
        assert_eq!(went_out(0), 2, "what went out is a level mark");
        let quarter = series::bar_height(&graph.chart, 1_000.0, plot.height, 1);
        assert_eq!(quarter, (f64::from(plot.height) / 4.0).round() as i32);
        assert_eq!(
            painted.pixel(column(&graph, 0).x, plot.bottom() - quarter),
            theme::role_graph_out()
        );
        // A single byte in a second is still something, and it stands on the
        // floor.
        assert_eq!(came_in(1), 1, "something is never nothing");
        assert_eq!(
            painted.pixel(column(&graph, 1).x, plot.bottom() - 1),
            theme::role_graph_in()
        );
        assert_eq!(went_out(1), 0);
        // Half the fastest in is half the plot, and the fastest out marks
        // its very top.
        assert_eq!(came_in(2), (plot.height + 1) / 2);
        assert_eq!(
            painted.pixel(column(&graph, 2).x, plot.y),
            theme::role_graph_out()
        );
        assert_eq!(went_out(2), 2);
        // A second that carried nothing leaves the floor bare.
        assert_eq!(came_in(3) + went_out(3), 0);
        assert_eq!(
            painted.count(column(&graph, 3), theme::role_graph_floor()),
            plot.height
        );
        // And no bar or mark reaches past the floor into the panel round it.
        let panel = graph.area;
        for margin in [
            Rect::new(panel.x, plot.y, plot.x - panel.x, plot.height),
            Rect::new(
                plot.right(),
                plot.y,
                panel.right() - plot.right(),
                plot.height,
            ),
            Rect::new(
                panel.x,
                plot.bottom(),
                panel.width,
                panel.bottom() - plot.bottom(),
            ),
        ] {
            assert!(!margin.is_empty());
            assert!(!painted.holds(margin, theme::role_graph_in()), "{margin:?}");
            assert!(
                !painted.holds(margin, theme::role_graph_out()),
                "{margin:?}"
            );
        }
    }

    #[test]
    fn the_key_beside_the_title_says_how_fast_each_way_carries_and_how_much_it_has() {
        let (app, graph) = carrying();
        let entries = &graph.legend.entries;
        assert_eq!(entries.len(), 2, "both ways have a key");
        assert_eq!(entries[0].shown, graph.received_text, "said whole");
        assert_eq!(entries[1].shown, graph.sent_text);
        assert!(graph.received_text.starts_with("In 0 B/s · "));
        assert!(graph.sent_text.starts_with("Out 0 B/s · "));
        let painted = render(&app);
        assert!(painted.holds(entries[0].swatch, theme::role_graph_in()));
        assert!(painted.holds(entries[1].swatch, theme::role_graph_out()));
        assert!(
            painted.inked(entries[0].label, theme::role_panel()) > 20,
            "what came in is written beside its colour"
        );
        let title = graph.chart.title;
        let before = Rect::new(title.x, title.y, entries[0].area.x - title.x, title.height);
        assert!(
            painted.inked(before, theme::role_panel()) > 20,
            "and the graph's title before the key"
        );
    }

    #[test]
    fn a_device_nothing_has_gone_through_says_so_rather_than_drawing_an_empty_floor() {
        let app = window();
        let graph = layout::compute(&app)
            .detail
            .graph
            .expect("the throughput graph");
        assert!(graph.is_empty(), "one reading is not yet a rate");
        let painted = render(&app);
        let plot = graph.chart.plot;
        assert!(!painted.holds(plot, theme::role_graph_in()));
        assert!(!painted.holds(plot, theme::role_graph_out()));
        assert!(
            painted.inked(plot, theme::role_graph_floor()) > 40,
            "the words are written on the floor"
        );
    }

    #[test]
    fn a_window_squeezed_to_its_smallest_still_paints_every_pixel() {
        let mut app = window();
        app.resize(theme::MINIMUM_WIDTH, theme::MINIMUM_HEIGHT);
        let painted = render(&app);
        let (w, h) = app.size();
        for (x, y) in [(0, 0), (w - 1, h - 1), (w / 2, h / 2)] {
            assert_eq!(painted.pixel(x, y) & 0xff00_0000, 0xff00_0000);
        }
    }

    /// The window's three faces, which are also the frames to look at when
    /// `SEEDDESK_APP_FRAME_DIR` asks for pictures:
    ///
    /// ```sh
    /// SEEDDESK_APP_FRAME_DIR=.artifacts/frames/settings make -C apps/settings unit
    /// ```
    #[test]
    fn the_wireless_page_the_wired_page_and_the_passphrase_paint_every_pixel() {
        let mut app = window();
        let mut faces = vec![render(&app)];
        app.select(1);
        faces.push(render(&app));
        app.select(0);
        app.activate(Target::Network(1));
        faces.push(render(&app));
        for painted in faces {
            painted.assert_opaque();
        }
    }
}
