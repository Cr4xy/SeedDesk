//! Single source of truth for window geometry and row display values: painter, pointer, keyboard,
//! and Point-at inspection all read the same Layout so draw, hit-testing, and inspection cannot
//! diverge.

use crate::service_locale as loc;
use seeddesk_app_drawing::text::Text;
use seeddesk_app_drawing::widget_source;
use seeddesk_app_widgets::chart::axis::Span;
use seeddesk_app_widgets::chart::legend::{self, Legend};
use seeddesk_app_widgets::chart::series::{Look, Series};
use seeddesk_app_widgets::chart::{Axis, Chart};
use seeddesk_app_widgets::dialog;
use seeddesk_app_widgets::scroll_view::Extent;
use seeddesk_app_widgets::scrollbar::Scrollbar;
use seeddesk_app_widgets::split_pane::{Split, SplitStyle};
use seeddesk_app_widgets::status_line::Style;
use seeddesk_app_widgets::switch;

use super::app::{Action, App, Passphrase, Target};
use super::geom::Rect;
use super::model::{
    Addressing, Device, DevicePresentation as _, Kind, KindPresentation as _, Network,
    NetworkPresentation as _, Reach, ReachPresentation as _, Security, SecurityPresentation as _,
    StatePresentation as _,
};
use super::traffic::{Rate, HISTORY};
use super::widget::WidgetSource;
use super::{configuration_ui, format, sheets, theme, ui};

pub const DEFINITION: WidgetSource = widget_source!(Definition);

pub const SIDEBAR_SPLIT: WidgetSource = widget_source!(Definition);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Switch {
    pub area: Rect,
    pub track: Rect,
    pub label: Rect,
    pub caption: &'static str,
    pub on: bool,
    pub enabled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Toolbar {
    pub area: Rect,
    pub networking: Switch,
    pub wireless: Option<Switch>,
    /// What the machine reaches, as a button that opens the Connectivity
    /// sheet. It is as wide as the longest thing it can say, so it never
    /// grows or shrinks under the pointer.
    pub reach: Rect,
    pub reach_text: String,
    /// The button that opens the Airplane mode sheet.
    pub radios: Rect,
    pub refresh: Rect,
    pub configure: Rect,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceRow {
    pub index: usize,
    pub area: Rect,
    pub mark: Rect,
    pub title: Rect,
    pub detail: Rect,
    pub title_text: String,
    pub detail_text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sidebar {
    pub area: Rect,
    pub heading: Rect,
    pub viewport: Rect,
    pub extent: Extent,
    pub bar: Scrollbar,
    pub rows: Vec<DeviceRow>,
    pub empty: Rect,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionButton {
    pub action: Action,
    pub area: Rect,
    pub label: &'static str,
    pub enabled: bool,
    pub primary: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fact {
    pub name: &'static str,
    pub value: String,
    pub area: Rect,
    pub label: Rect,
    pub reading: Rect,
}

pub const GRAPH_TITLE: &str = "Throughput";
pub const GRAPH_EMPTY: &str = "Nothing has gone through this device yet";
/// The most boxes **Point at...** reports one of the graph's series as: one
/// for every rate the graph can hold.
pub const GRAPH_REGIONS: usize = HISTORY;

#[derive(Clone, Debug, PartialEq)]
pub struct Graph {
    pub area: Rect,
    pub chart: Chart,
    pub legend: Legend,
    pub received_text: String,
    pub sent_text: String,
    /// Every rate kept for this interface, oldest first, each way, as the
    /// chart draws them: the n-th at n along the bottom, a column one wide,
    /// at its bytes a second up the side.
    pub received: Vec<(f64, f64)>,
    pub sent: Vec<(f64, f64)>,
    /// What the top of the plot is worth, in bytes a second.
    pub ceiling: f64,
}

impl Graph {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.received.is_empty() || self.ceiling <= 0.0
    }

    /// What came in, as bars standing on the floor, and what went out, as a
    /// mark at its own height over them, so both can be read in one column.
    #[must_use]
    pub fn series(&self) -> [Series<'_>; 2] {
        [
            Series::new(
                &self.received_text,
                theme::role_graph_in(),
                Look::bars(1.0),
                &self.received,
            ),
            Series::new(
                &self.sent_text,
                theme::role_graph_out(),
                Look::Marks {
                    width: 1.0,
                    thickness: 2,
                    least: 1,
                },
                &self.sent,
            ),
        ]
    }

    #[must_use]
    pub fn names(&self) -> [&str; 2] {
        [&self.received_text, &self.sent_text]
    }

    #[must_use]
    pub fn label(&self) -> String {
        format!("{} · {}", self.received_text, self.sent_text)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetworkRow {
    pub index: usize,
    pub area: Rect,
    pub bars: Rect,
    /// Where the padlock goes on a network that wants something typed. The box
    /// is kept for an open network too, so every name in the list starts at
    /// the same place.
    pub lock: Option<Rect>,
    pub name: Rect,
    pub detail: Rect,
    pub forget: Option<Rect>,
    pub edit: Option<Rect>,
    pub name_text: String,
    pub detail_text: String,
    pub joined: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Networks {
    pub area: Rect,
    pub heading: Rect,
    pub heading_text: String,
    pub list: Rect,
    pub rows: Vec<NetworkRow>,
    pub bar: Scrollbar,
    pub extent: Extent,
    pub empty: Rect,
    pub empty_text: &'static str,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Detail {
    pub area: Rect,
    pub heading: Rect,
    pub heading_text: String,
    pub subtitle: Rect,
    pub subtitle_text: String,
    pub actions: Vec<ActionButton>,
    pub facts: Vec<Fact>,
    pub facts_panel: Rect,
    /// How many rows the facts take, which decides where everything under
    /// them stands.
    pub fact_rows: usize,
    pub graph: Option<Graph>,
    pub networks: Option<Networks>,
    pub empty: Rect,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sheet {
    pub frame: dialog::Placed,
    pub heading_text: String,
    pub note_text: String,
    pub field: Rect,
    pub text: Rect,
    pub show: Rect,
    pub show_label: &'static str,
    pub status: Rect,
    pub status_text: String,
    pub pending: bool,
}

impl Sheet {
    #[must_use]
    pub fn area(&self) -> Rect {
        self.frame.panel
    }

    #[must_use]
    pub fn cancel(&self) -> Rect {
        self.frame.buttons.first().copied().unwrap_or(Rect::EMPTY)
    }

    #[must_use]
    pub fn join(&self) -> Rect {
        self.frame.buttons.get(1).copied().unwrap_or(Rect::EMPTY)
    }
}

#[must_use]
pub fn sheet_answers(join: bool) -> [dialog::Button<'static>; 2] {
    [
        dialog::Button::plain(loc::text("Cancel")),
        dialog::Button::primary(loc::text("Join")).enabled(join),
    ]
}

#[must_use]
pub fn sheet_spec<'a>(sheet: &'a Sheet, answers: &'a [dialog::Button<'a>]) -> dialog::Spec<'a> {
    dialog::Spec::new(&sheet.heading_text, &sheet.note_text, answers)
        .content(dialog::Content::exactly(
            theme::field_height()
                + theme::role_gap()
                + theme::button_height()
                + theme::role_gap()
                + theme::line_height() * 3,
        ))
        .width(theme::sheet_width())
}

#[derive(Clone, Debug, PartialEq)]
pub struct Layout {
    pub inactive: Vec<Rect>,
    pub window: Rect,
    pub toolbar: Toolbar,
    pub split: Split,
    pub sidebar: Sidebar,
    pub detail: Detail,
    pub status: Rect,
    pub sheet: Option<Sheet>,
    /// Connectivity, Airplane mode or Share, when one is open.
    pub panel: Option<sheets::Layout>,
}

impl Layout {
    /// Whether the pointer at `(x, y)` is on a list whose rows can be
    /// pressed, its scrollbar included. An empty list says only words, which
    /// the first rows may replace at once.
    #[must_use]
    pub fn on_a_list(&self, x: f64, y: f64) -> bool {
        let side = &self.sidebar;
        let networks = self.detail.networks.as_ref();
        (!side.rows.is_empty() && side.viewport.holds(x, y))
            || (side.bar.is_shown() && side.bar.track.holds(x, y))
            || networks.is_some_and(|n| {
                (!n.rows.is_empty() && n.list.holds(x, y))
                    || (n.bar.is_shown() && n.bar.track.holds(x, y))
            })
    }
}

#[must_use]
pub fn compute(app: &App) -> Layout {
    let (width, height) = app.size();
    let window = Rect::new(0, 0, width, height);
    let (toolbar_area, rest) = window.split_top(theme::toolbar_height());
    let (body, status) = rest.split_bottom(Style::document().height);
    let split = app.sidebar_split.layout(body, 1, &SplitStyle::standard());

    let mut layout = Layout {
        inactive: Vec::new(),
        window,
        toolbar: toolbar(app, toolbar_area),
        split,
        sidebar: sidebar(app, split.first),
        detail: detail(app, split.second),
        status,
        sheet: app
            .sheet
            .as_ref()
            .map(|open| sheet(&app.text, open, window)),
        panel: sheets::layout(app, window),
    };
    let cause = app
        .selected_device()
        .map(|d| (d.path.clone(), layout.detail.fact_rows));
    let mut targets = Vec::new();
    if let Some(networks) = &layout.detail.networks {
        targets.push((
            Target::Thumb,
            Rect {
                x: networks.list.x,
                y: networks.list.y,
                width: (networks.bar.track.right() - networks.list.x).max(networks.list.width),
                height: networks.list.height,
            },
        ));
        for row in &networks.rows {
            targets.push((Target::Network(row.index), row.area));
            if let Some(rect) = row.forget {
                targets.push((Target::Forget(row.index), rect));
            }
            if let Some(rect) = row.edit {
                targets.push((Target::EditEnterprise(row.index), rect));
            }
        }
    }
    let now = seeddesk_ui::clock::behaviour();
    let mut guard = app.moved_controls.borrow_mut();
    // The first device takes the place of words nobody could press. One that
    // takes another's place without being chosen moves what can be pressed;
    // choosing one resets the guard itself.
    if app.moved_cause.borrow().is_none() {
        guard.reset();
    }
    app.moved_cause.borrow_mut().clone_from(&cause);
    guard.observe(cause, targets, now);
    layout.inactive = guard.inactive_rects(now).copied().collect();
    layout
}

fn toolbar(app: &App, area: Rect) -> Toolbar {
    let inner = area.inset_xy(theme::margin(), 0);
    let mut x = inner.x;
    let mut switch = |caption: &'static str, on: bool, enabled: bool| {
        let width = switch::width(&app.text, caption, inner.height);
        let whole = Rect::new(x, inner.y, width, inner.height);
        x += width + theme::margin() + theme::role_gap();
        let track = switch::track_in(whole);
        let label_x = track.right() + theme::role_gap();
        Switch {
            area: whole,
            track,
            label: Rect::new(
                label_x,
                whole.y,
                (whole.right() - label_x).max(0),
                whole.height,
            ),
            caption,
            on,
            enabled,
        }
    };
    let networking = switch(loc::text("Networking"), app.networking(), true);
    let wireless = app.machine.has_wireless.then(|| {
        switch(
            loc::text("Wi-Fi"),
            app.wireless(),
            app.networking() && app.machine.wireless_hardware,
        )
    });

    let btn_y = inner.y + (inner.height - theme::button_height()) / 2;
    let btn_h = theme::button_height();
    let refresh_w = ui::button_width(&app.text, loc::text("Refresh"));
    let refresh = Rect::new(inner.right() - refresh_w, btn_y, refresh_w, btn_h);
    let configure_w = ui::button_width(
        &app.text,
        &app.configuration.catalog().text(configuration_ui::TITLE),
    );
    let configure = Rect::new(
        refresh.x - theme::role_gap() - configure_w,
        btn_y,
        configure_w,
        btn_h,
    );
    let radios_w = ui::button_width(&app.text, loc::text("Airplane mode…"));
    let radios_room = (configure.x - theme::role_gap() - x).max(0);
    let radios = Rect::new(
        (configure.x - theme::role_gap() - radios_w).max(x),
        btn_y,
        radios_w.min(radios_room),
        btn_h,
    );
    // Everything the reach can say, so its button keeps one width.
    let widest = ["Asking…", "Networking is off", "Connected", "Not connected"]
        .into_iter()
        .map(loc::text)
        .chain(
            [
                Reach::Unknown,
                Reach::None,
                Reach::Portal,
                Reach::Limited,
                Reach::Full,
            ]
            .map(Reach::label),
        )
        .map(|s| ui::button_width(&app.text, s))
        .max()
        .unwrap_or(0);
    let reach = Rect::new(
        x,
        btn_y,
        widest.min((radios.x - theme::role_gap() - x).max(0)),
        btn_h,
    );
    Toolbar {
        area,
        networking,
        wireless,
        reach,
        reach_text: app.summary(),
        radios,
        refresh,
        configure,
    }
}

fn sidebar(app: &App, area: Rect) -> Sidebar {
    let inner = area.inset(theme::margin());
    let (heading, list) = inner.split_top(theme::text_size() as i32 + theme::role_gap());
    // Keep the gutter even when no scrollbar is needed, so rows do not move.
    let (viewport, track) = list.split_right(theme::role_scrollbar_width() + theme::role_gap());
    let track = track.split_left(theme::role_gap()).1;
    let stride = theme::device_row_height() + 2;
    let content = i32::try_from(app.devices().count())
        .unwrap_or(i32::MAX)
        .saturating_mul(stride);
    let extent = Extent::pixels(content, viewport.height);
    let offset = i32::try_from(app.devices_scroll.within(extent)).unwrap_or(i32::MAX);
    let bar = app.devices_scroll.bar(track, extent);
    let mut rows = Vec::new();
    for (index, device) in app.devices().enumerate() {
        let top = viewport
            .y
            .saturating_add(
                i32::try_from(index)
                    .unwrap_or(i32::MAX)
                    .saturating_mul(stride),
            )
            .saturating_sub(offset);
        let whole = Rect::new(viewport.x, top, viewport.width, theme::device_row_height());
        if whole.intersect(viewport).is_empty() {
            continue;
        }
        let body = whole.inset_xy(theme::role_gap(), theme::role_gap());
        let (mark, text_area) = body.split_left(6);
        let (title, detail) = text_area
            .inset_xy(theme::role_gap(), 0)
            .split_top(body.height / 2);
        rows.push(DeviceRow {
            index,
            area: whole,
            mark: Rect::new(mark.x, mark.y, 4, mark.height),
            title,
            detail,
            title_text: device.title(),
            detail_text: sidebar_detail(device),
        });
    }
    Sidebar {
        area,
        heading,
        viewport,
        extent,
        bar,
        rows,
        empty: viewport,
    }
}

fn sidebar_detail(device: &Device) -> String {
    let state = device.state.label();
    if device.interface.is_empty() {
        state.to_owned()
    } else {
        format!("{} · {state}", device.interface)
    }
}

fn detail(app: &App, area: Rect) -> Detail {
    let inner = area.inset(theme::margin());
    let Some(device) = app.selected_device() else {
        return Detail {
            area,
            heading: Rect::EMPTY,
            heading_text: String::new(),
            subtitle: Rect::EMPTY,
            subtitle_text: String::new(),
            actions: Vec::new(),
            facts: Vec::new(),
            facts_panel: Rect::EMPTY,
            fact_rows: 0,
            graph: None,
            networks: None,
            empty: inner,
        };
    };

    let (heading, rest) = inner.split_top(26);
    let (subtitle, rest) = rest.split_top(20);
    let (_, rest) = rest.split_top(theme::role_gap());
    let (action_row, rest) = rest.split_top(theme::button_height());
    let (_, rest) = rest.split_top(theme::margin());

    let mut actions = Vec::new();
    let mut x = action_row.x;
    for (action, name, primary) in [
        (Action::Connect, "Connect", true),
        (Action::Disconnect, "Disconnect", false),
        (Action::Scan, "Scan", false),
        (Action::Share, "Share…", false),
        (Action::Sim, "Unlock SIM…", false),
    ] {
        if (matches!(action, Action::Scan | Action::Share) && device.kind != Kind::Wireless)
            || (action == Action::Sim && device.kind != Kind::Modem)
        {
            continue;
        }
        let label = loc::text(name);
        let width = ui::button_width(&app.text, label);
        actions.push(ActionButton {
            action,
            area: Rect::new(x, action_row.y, width, action_row.height),
            label,
            enabled: app.can(action),
            primary,
        });
        x += width + theme::role_gap();
    }

    let (facts, fact_rows, facts_panel, rest) = facts(device, rest);
    let wireless = device.kind == Kind::Wireless;
    // A radio has a list of networks under the graph; a socket has nothing
    // under it, and a graph stretched down the whole pane would be saying more
    // about an unplugged cable than there is to say.
    let graph_height = if wireless {
        96
    } else {
        rest.height.clamp(96, 160)
    };
    let (graph_area, rest) = rest.split_top(graph_height.min(rest.height));
    let graph = (!graph_area.is_empty()).then(|| self::graph(app, device, graph_area));
    let networks = (wireless && rest.height > theme::margin()).then(|| {
        let (_, list_area) = rest.split_top(theme::margin());
        self::networks(app, device, list_area)
    });

    Detail {
        area,
        heading,
        heading_text: device.title(),
        subtitle,
        subtitle_text: detail_subtitle(device),
        actions,
        facts,
        facts_panel,
        fact_rows,
        graph,
        networks,
        empty: Rect::EMPTY,
    }
}

fn detail_subtitle(device: &Device) -> String {
    let mut line = format!("{} · {}", device.kind.label(), device.state.label());
    if let Some(reason) = device.reason {
        line.push_str(" · ");
        line.push_str(loc::text(reason));
    }
    line
}

pub const FACTS_DEFINITION: WidgetSource = widget_source!(Definition);

/// How many rows the facts about this device take.
#[must_use]
pub fn fact_rows(device: &Device) -> usize {
    rows_for(&device_facts(device), &address_facts(device))
}

fn rows_for<T>(left: &[T], right: &[T]) -> usize {
    left.len().max(right.len()).max(1)
}

fn facts(device: &Device, area: Rect) -> (Vec<Fact>, usize, Rect, Rect) {
    let (left, right) = (device_facts(device), address_facts(device));
    let rows = rows_for(&left, &right);
    let row_height = 21;
    let (panel, rest) =
        area.split_top(((rows as i32) * row_height + theme::role_gap() * 2).min(area.height));
    let body = panel.inset_xy(theme::margin(), theme::role_gap());
    let (left_col, right_col) = body.split_left(body.width / 2 - theme::role_gap());

    let mut placed = Vec::new();
    for (col, entries) in [(left_col, left), (right_col, right)] {
        for (index, (name, value)) in entries.into_iter().enumerate() {
            let whole = Rect::new(
                col.x,
                col.y + (index as i32) * row_height,
                col.width,
                row_height,
            );
            let (label, reading) = whole.split_left(116);
            placed.push(Fact {
                name,
                value,
                area: whole,
                label,
                reading,
            });
        }
    }
    (placed, rows, panel, rest)
}

fn device_facts(device: &Device) -> Vec<(&'static str, String)> {
    let dash = |s: &str| {
        if s.is_empty() {
            "—".to_owned()
        } else {
            s.to_owned()
        }
    };
    let mut facts = vec![(loc::text("Interface"), dash(&device.interface))];
    if !device.driver.is_empty() {
        facts.push((loc::text("Driver"), device.driver.clone()));
    }
    if !device.hardware_address.is_empty() {
        facts.push((
            loc::text("Hardware address"),
            device.hardware_address.clone(),
        ));
    }
    let speed = if device.kind == Kind::Wireless {
        format::wireless_speed(device.speed)
    } else {
        format::wired_speed(device.speed)
    };
    facts.push((loc::text("Link speed"), speed));
    if let Some(carrier) = device.carrier {
        facts.push((
            loc::text("Cable"),
            loc::text(if carrier { "Plugged in" } else { "Unplugged" }).to_owned(),
        ));
    }
    if let Some(joined) = device.joined() {
        facts.push((
            loc::text("Signal"),
            format!(
                "{}% · {}",
                joined.strength,
                format::strength(joined.strength)
            ),
        ));
        facts.push((
            loc::text("Security"),
            format!("{} · {}", joined.security.label(), joined.band())
                .trim_end_matches(" · ")
                .to_owned(),
        ));
    }
    if device.mtu > 0 {
        facts.push((loc::text("MTU"), device.mtu.to_string()));
    }
    facts
}

fn address_facts(device: &Device) -> Vec<(&'static str, String)> {
    let written = |a: &Addressing| -> Vec<String> {
        a.addresses
            .iter()
            .map(|e| format::address(&e.address, e.prefix))
            .collect()
    };
    let mut facts = vec![(
        loc::text("IPv4 address"),
        format::list(&written(&device.ipv4)),
    )];
    if !device.ipv4.is_empty() {
        let gw = if device.ipv4.gateway.is_empty() {
            "—".into()
        } else {
            device.ipv4.gateway.clone()
        };
        facts.push((loc::text("IPv4 gateway"), gw));
    }
    if !device.ipv6.is_empty() {
        facts.push((
            loc::text("IPv6 address"),
            format::list(&written(&device.ipv6)),
        ));
    }
    if !device.ipv6.gateway.is_empty() {
        facts.push((loc::text("IPv6 gateway"), device.ipv6.gateway.clone()));
    }
    let nameservers: Vec<_> = device
        .ipv4
        .nameservers
        .iter()
        .chain(&device.ipv6.nameservers)
        .cloned()
        .collect();
    if !device.ipv4.is_empty() || !nameservers.is_empty() {
        facts.push((loc::text("Name servers"), format::list(&nameservers)));
    }
    let domains: Vec<_> = device
        .ipv4
        .domains
        .iter()
        .chain(&device.ipv6.domains)
        .cloned()
        .collect();
    if !domains.is_empty() {
        facts.push((loc::text("Search domains"), format::list(&domains)));
    }
    facts
}

fn graph(app: &App, device: &Device, area: Rect) -> Graph {
    let rate = app.traffic.rate(&device.interface);
    let history: Vec<Rate> = app.traffic.history(&device.interface);
    // The graph is drawn against the fastest either way has been over what it
    // shows, so its shape does not jump about as the newest reading arrives,
    // and every reading kept is a column of it however irregularly they came.
    let ceiling = app.traffic.ceiling(&device.interface);
    let style = theme::graph_style();
    let title = loc::text(GRAPH_TITLE);
    let chart = Chart::lay_out(
        area,
        Axis::plain(
            Span::new(0.0, history.len() as f64),
            loc::text("Readings, oldest first"),
        ),
        Axis::plain(Span::new(0.0, ceiling), loc::text("Bytes a second")),
        true,
        app.text.measure(title, style.title_size),
        &style,
    )
    .titled(title);
    // The rate says what is happening now and the total says what has
    // happened since the machine started, which is the question anybody
    // watching a download actually has.
    let summary = |tmpl, bps, bytes| {
        loc::format(
            tmpl,
            &[
                ("value", &format::rate(bps)),
                ("value2", &seeddesk_app_services::files::format_size(bytes)),
            ],
        )
    };
    let received_text = summary(
        "In {value} · {value2}",
        rate.received,
        device.counters.received,
    );
    let sent_text = summary("Out {value} · {value2}", rate.sent, device.counters.sent);
    // Each way keeps its own half of the key, so neither moves as the other's
    // reading grows a digit.
    let legend = legend::lay_out_even(
        &app.text,
        chart.legend,
        &[&received_text, &sent_text],
        style.title_size,
    );
    let along = |pick: fn(&Rate) -> f64| -> Vec<(f64, f64)> {
        history
            .iter()
            .enumerate()
            .map(|(i, r)| (i as f64, pick(r)))
            .collect()
    };
    Graph {
        area,
        received: along(|r| r.received),
        sent: along(|r| r.sent),
        chart,
        legend,
        received_text,
        sent_text,
        ceiling,
    }
}

fn networks(app: &App, device: &Device, area: Rect) -> Networks {
    let (heading, list) = area.split_top(20);
    let row_h = theme::network_row_height();
    let visible = device.networks.len() as i32 * row_h;
    // Keep the gutter even when no scrollbar is needed: a scan that hears
    // more networks must not move the buttons on the rows sideways.
    let (list_area, track) = list.split_right(theme::role_scrollbar_width());
    let extent = Extent::pixels(visible, list_area.height);
    let scroll = i32::try_from(app.scroll.within(extent)).unwrap_or(0);

    let mut rows = Vec::new();
    for (index, network) in device.networks.iter().enumerate() {
        let top = list_area.y + (index as i32) * row_h - scroll;
        if top + row_h <= list_area.y {
            continue;
        }
        if top >= list_area.bottom() {
            break;
        }
        let whole = Rect::new(list_area.x, top, list_area.width, row_h);
        let body = whole.inset_xy(theme::role_gap(), 4);
        let (bars, rest) = body.split_left(22);
        let (lock, rest) = rest.split_left(theme::role_gap() + 11);
        let rest = rest.inset_xy(theme::role_gap(), 0);
        let forget = network.saved.as_ref().map(|_| {
            let width = theme::small_button_width(&app.text, loc::text("Forget"));
            let h = theme::small_button_height();
            Rect::new(
                rest.right() - width,
                rest.y + (rest.height - h) / 2,
                width,
                h,
            )
        });
        let edit = forget
            .filter(|_| network.security == Security::Enterprise)
            .map(|b| {
                let width = theme::small_button_width(&app.text, loc::text("Edit"));
                Rect::new(b.x - 6 - width, b.y, width, b.height)
            });
        let text_w = edit
            .or(forget)
            .map_or(rest.width, |b| b.x - theme::role_gap() - rest.x);
        let (name, detail) = Rect::new(rest.x, rest.y, text_w.max(0), rest.height)
            .split_left((text_w.max(0) * 5 / 9).max(0));
        rows.push(NetworkRow {
            index,
            area: whole,
            bars,
            lock: (network.security != Security::Open).then(|| {
                Rect::new(
                    lock.x + theme::role_gap(),
                    lock.y + 2,
                    11,
                    (lock.height - 4).max(1),
                )
            }),
            name,
            detail,
            forget,
            edit,
            name_text: network.name.clone(),
            detail_text: network_detail(network),
            joined: network.active,
        });
    }

    Networks {
        area,
        heading,
        heading_text: networks_heading(app, device),
        list: list_area,
        rows,
        bar: app.scroll.bar(track, extent).inset(1),
        extent,
        empty: list_area,
        empty_text: loc::text(if app.wireless() {
            "No networks are on the air here yet"
        } else {
            "The radio is switched off"
        }),
    }
}

fn networks_heading(app: &App, device: &Device) -> String {
    if app.scanning() {
        return loc::text("Looking for networks…").to_owned();
    }
    match device.networks.len() {
        0 => loc::text("Networks").to_owned(),
        n => {
            let count = seeddesk_app_services::regional::integer(n);
            loc::plural("network.count", n as u64, &[("count", &count)])
        }
    }
}

fn network_detail(network: &Network) -> String {
    let mut parts = Vec::new();
    if network.active {
        parts.push(loc::text("Connected").to_owned());
    } else if network.saved.is_some() {
        parts.push(loc::text("Saved").to_owned());
    }
    parts.push(network.security.label().to_owned());
    let band = network.band();
    if !band.is_empty() {
        parts.push(band.to_owned());
    }
    parts.push(format!("{}%", network.strength));
    parts.join(" · ")
}

fn sheet(text: &Text, open: &Passphrase, window: Rect) -> Sheet {
    let mut sheet = Sheet {
        frame: dialog::Placed::default(),
        heading_text: loc::format("Join {value}", &[("value", &open.network_name)]),
        note_text: loc::format(
            "{value} · {value2}% signal",
            &[
                ("value", open.security.label()),
                ("value2", &open.strength.to_string()),
            ],
        ),
        field: Rect::EMPTY,
        text: Rect::EMPTY,
        show: Rect::EMPTY,
        status: Rect::EMPTY,
        status_text: if !open.available {
            loc::text("This network is not available now. Your passphrase is kept here.").into()
        } else {
            open.status
                .for_language(seeddesk_app_services::regional::preferences().language)
        },
        pending: open.busy(),
        show_label: loc::text(if open.visible {
            "Hide passphrase"
        } else {
            "Show passphrase"
        }),
    };
    let answers = sheet_answers(true);
    sheet.frame = dialog::layout(
        window,
        text,
        &sheet_spec(&sheet, &answers),
        &dialog::DialogStyle::standard(),
    );
    let (field, rest) = sheet.frame.content.split_top(theme::field_height());
    let (_, show_row) = rest.split_top(theme::role_gap());
    sheet.field = field;
    sheet.text = field.inset_xy(theme::role_gap(), 0);
    let show_w = (text.measure(sheet.show_label, theme::text_size()) + 2 * theme::role_gap())
        .max(132)
        .min(show_row.width);
    sheet.show = Rect::new(show_row.x, show_row.y, show_w, theme::button_height());
    sheet.status = Rect::new(
        show_row.x,
        sheet.show.bottom() + theme::role_gap(),
        show_row.width,
        theme::line_height() * 3,
    );
    sheet
}

#[cfg(test)]
mod tests {
    use super::{compute, Layout, Style};
    use crate::pages::network::app::{App, Focus, Key, Target};
    use crate::pages::network::fixture::{self, window};
    use crate::pages::network::model::Addressing;
    use crate::pages::network::theme;

    fn fact(layout: &Layout, name: &str) -> Option<String> {
        layout
            .detail
            .facts
            .iter()
            .find(|f| f.name == name)
            .map(|f| f.value.clone())
    }

    #[test]
    fn every_region_of_the_window_is_inside_the_window() {
        let layout = compute(&window());
        for area in [
            layout.toolbar.area,
            layout.sidebar.area,
            layout.detail.area,
            layout.status,
        ] {
            assert!(area.x >= 0 && area.y >= 0, "{area:?}");
            assert!(area.right() <= layout.window.right(), "{area:?}");
            assert!(area.bottom() <= layout.window.bottom(), "{area:?}");
        }
        assert_eq!(layout.toolbar.area.height, theme::toolbar_height());
        assert_eq!(layout.status.height, Style::document().height);
        assert_eq!(layout.sidebar.area, layout.split.first);
        assert_eq!(layout.detail.area, layout.split.second);
        assert_eq!(layout.split.divider.x, layout.sidebar.area.right());
        assert_eq!(layout.detail.area.x, layout.split.divider.right());
        assert_eq!(layout.detail.area.right(), layout.window.right());
    }

    #[test]
    fn the_sidebar_is_as_wide_as_its_divider_says() {
        let mut app = window();
        let before = compute(&app);
        assert_eq!(
            before.sidebar.area.width,
            seeddesk_ui::appearance::metric(264)
        );
        let drag = |app: &mut App, to_x: f64, at_ms: u32| {
            let held = compute(app);
            let (x, y) = (
                f64::from(held.split.grip.centre_x()),
                f64::from(held.split.grip.centre_y()),
            );
            assert!(app.sidebar_split.press(&held.split, x, y, at_ms).taken);
            app.sidebar_split.motion(&held.split, to_x, y);
            assert!(app.sidebar_split.release().taken);
        };
        let start_x = f64::from(before.split.grip.centre_x());
        drag(&mut app, start_x + 40.0, 0);
        let after = compute(&app);
        assert_eq!(after.sidebar.area.width, before.sidebar.area.width + 40);
        assert_eq!(after.detail.area.x, before.detail.area.x + 40);
        assert_eq!(after.detail.area.right(), after.window.right());

        drag(&mut app, 5_000.0, 1_000);
        assert_eq!(
            compute(&app).detail.area.width,
            theme::sidebar_sizes().other_least,
            "the detail pane keeps its least"
        );
        drag(&mut app, -5_000.0, 2_000);
        assert_eq!(
            compute(&app).sidebar.area.width,
            theme::sidebar_sizes().least
        );
    }

    #[test]
    fn the_sidebar_shows_every_device_a_person_would_switch() {
        let layout = compute(&window());
        let titles: Vec<_> = layout
            .sidebar
            .rows
            .iter()
            .map(|r| r.title_text.clone())
            .collect();
        assert_eq!(titles, vec!["Kitchen".to_owned(), "Wired".to_owned()]);
        assert!(
            layout
                .sidebar
                .rows
                .iter()
                .all(|r| !r.detail_text.is_empty()),
            "every row says what it is doing"
        );
        assert!(layout.sidebar.rows[1].detail_text.contains("enp1s0"));
    }

    #[test]
    fn the_selected_device_is_the_one_the_detail_pane_is_about() {
        let mut app = window();
        let layout = compute(&app);
        assert_eq!(layout.detail.heading_text, "Kitchen");
        assert!(layout.detail.subtitle_text.starts_with("Wi-Fi"));
        app.select(1);
        let layout = compute(&app);
        assert_eq!(layout.detail.heading_text, "Wired");
        assert!(
            layout
                .detail
                .subtitle_text
                .contains("The cable is unplugged"),
            "{}",
            layout.detail.subtitle_text
        );
    }

    #[test]
    fn a_wireless_device_lists_the_networks_and_a_wired_one_does_not() {
        let mut app = window();
        let networks = compute(&app).detail.networks.expect("the list of networks");
        assert_eq!(networks.rows.len(), 3);
        assert!(networks.rows[0].joined);
        assert_eq!(networks.rows[0].name_text, "Kitchen");
        assert!(networks.rows[0].detail_text.starts_with("Connected"));
        assert!(
            networks.rows[0].forget.is_some(),
            "a stored network can be forgotten"
        );
        assert!(
            networks.rows[2].forget.is_none(),
            "a network nobody has joined has nothing to forget"
        );
        assert!(
            networks.rows[0].lock.is_some(),
            "a network that wants a passphrase says so at a glance"
        );
        assert!(
            networks.rows[2].lock.is_none(),
            "and an open one says nothing"
        );
        assert_eq!(networks.heading_text, "3 networks");

        app.select(1);
        assert!(compute(&app).detail.networks.is_none());
    }

    #[test]
    fn every_action_the_device_offers_is_a_box_the_pointer_can_reach() {
        let layout = compute(&window());
        let labels: Vec<_> = layout.detail.actions.iter().map(|b| b.label).collect();
        assert_eq!(labels, vec!["Connect", "Disconnect", "Scan", "Share…"]);
        for button in &layout.detail.actions {
            assert!(button.area.width > 0 && button.area.height > 0);
            assert!(layout.detail.area.intersect(button.area) == button.area);
        }
        assert!(
            !layout.detail.actions[0].enabled,
            "a connected device is not connected again"
        );
        assert!(layout.detail.actions[1].enabled);
    }

    #[test]
    fn both_families_keep_their_gateway_dns_and_domain_information() {
        for ipv4 in [false, true] {
            let mut machine = fixture::described();
            let device = &mut machine.devices[0];
            if !ipv4 {
                device.ipv4 = Default::default();
            }
            device.ipv6.gateway = "fe80::1".into();
            device.ipv6.nameservers = vec!["2001:db8::53".into()];
            device.ipv6.domains = vec!["ipv6.test".into()];
            let facts = super::address_facts(device);
            let named = |name| facts.iter().find(|(l, _)| *l == name).unwrap().1.clone();
            assert_eq!(named("IPv6 gateway"), "fe80::1");
            assert!(named("Name servers").contains("2001:db8::53"));
            assert!(named("Search domains").contains("ipv6.test"));
            if ipv4 {
                assert!(named("Name servers").contains("192.168.1.1"));
                assert!(named("Search domains").contains("lan"));
            }
        }
        assert!(!Addressing {
            domains: vec!["example.test".into()],
            ..Default::default()
        }
        .is_empty());
    }

    #[test]
    fn an_arriving_gateway_protects_the_wireless_controls_it_displaces() {
        let Some(_environment) =
            seeddesk_app_storage::test_support::isolated_test("network-address-arrival")
        else {
            return;
        };
        seeddesk_settings_ui::test_support::install_frozen_clock();
        let mut initial = App::for_test();
        assert!(compute(&initial).inactive.is_empty());
        initial.describe(fixture::described(), 0);
        assert!(compute(&initial).inactive.is_empty());
        assert!(initial.enabled(Target::Network(1)));
        initial.select(1);
        assert!(
            compute(&initial).inactive.is_empty(),
            "a device switch is immediately usable"
        );

        let mut app = window();
        // Make the address column determine the facts panel's height.
        let dev = &mut app.machine.devices[0];
        dev.driver.clear();
        dev.hardware_address.clear();
        dev.mtu = 0;
        dev.ipv6.gateway.clear();
        let before = compute(&app);
        app.machine.devices[0].ipv6.gateway = "fe80::1".into();
        let arrived = compute(&app);
        assert_ne!(
            before.detail.networks.unwrap().list,
            arrived.detail.networks.as_ref().unwrap().list
        );
        let (x, y) = arrived.detail.networks.as_ref().unwrap().rows[0]
            .area
            .middle();
        assert_eq!(app.target_in(&arrived, x, y), None);
        app.pressed(x, y);
        app.released(x, y);
        assert!(app.outbox.is_empty());
        app.focus = Focus::Networks;
        app.network_cursor = 1;
        app.key(Key::Enter, Default::default(), None);
        assert!(
            app.sheet.is_some(),
            "keyboard activation reaches the focused network"
        );
        app.key(Key::Character, Default::default(), Some("typed"));
        app.pasted("paste");
        assert_eq!(app.sheet.as_ref().unwrap().field.text(), "typedpaste");
        app.pressed(x, y);
        app.moved_controls
            .get_mut()
            .expire(seeddesk_ui::clock::behaviour() + seeddesk_ui::appearance::TARGET_SETTLE);
        app.released(x, y);
        assert!(
            app.outbox.is_empty(),
            "a blocked press cannot activate after expiry"
        );
        assert!(compute(&app).inactive.is_empty());
    }

    #[test]
    fn a_device_taking_anothers_place_protects_the_networks_it_brings() {
        let Some(_environment) =
            seeddesk_app_storage::test_support::isolated_test("network-device-replaced")
        else {
            return;
        };
        seeddesk_settings_ui::test_support::install_frozen_clock();
        let mut machine = fixture::described();
        let mut other = machine.devices[0].clone();
        other.path = "/device/other".into();
        other.networks.truncate(1);
        // One fact fewer puts its networks higher on the page.
        other.driver.clear();
        machine.devices.insert(1, other);
        let mut app = App::for_test();
        app.resize(theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT);
        app.describe(machine.clone(), 0);
        assert!(compute(&app).inactive.is_empty());
        machine.devices.remove(0);
        app.describe(machine.clone(), 0);
        assert_eq!(app.selected_device().unwrap().path, "/device/other");
        assert!(!compute(&app).inactive.is_empty());
        assert!(!app.enabled(Target::Forget(0)));
        app.moved_controls
            .get_mut()
            .expire(seeddesk_ui::clock::behaviour() + seeddesk_ui::appearance::TARGET_SETTLE);
        assert!(app.enabled(Target::Forget(0)));
    }

    #[test]
    fn the_facts_say_the_address_the_device_actually_holds() {
        let layout = compute(&window());
        for (name, expected) in [
            ("IPv4 address", "192.168.1.24/24"),
            ("IPv4 gateway", "192.168.1.1"),
            ("Name servers", "192.168.1.1"),
            ("Interface", "wlp2s0"),
            ("Link speed", "585 Mb/s"),
            ("Search domains", "lan"),
        ] {
            assert_eq!(fact(&layout, name).as_deref(), Some(expected));
        }
        assert!(fact(&layout, "Signal").is_some_and(|v| v.contains("82%")));
        crate::service_locale::in_language(seeddesk_locale::Language::German, || {
            let layout = compute(&window());
            assert_eq!(fact(&layout, "Schnittstelle").as_deref(), Some("wlp2s0"));
            assert!(fact(&layout, "Treiber").is_some());
            assert!(fact(&layout, "Interface").is_none() && fact(&layout, "Driver").is_none());
        });
    }

    #[test]
    fn a_wired_socket_with_nothing_in_it_says_so_and_holds_no_address() {
        let mut app = window();
        app.select(1);
        let layout = compute(&app);
        assert_eq!(fact(&layout, "Cable").as_deref(), Some("Unplugged"));
        assert_eq!(fact(&layout, "IPv4 address").as_deref(), Some("—"));
        assert_eq!(fact(&layout, "Link speed").as_deref(), Some("Unknown"));
    }

    #[test]
    fn the_toolbar_offers_the_radio_only_on_a_machine_that_has_one() {
        let layout = compute(&window());
        assert!(layout.toolbar.networking.on);
        let wireless = layout.toolbar.wireless.expect("the radio switch");
        assert!(wireless.on && wireless.enabled);
        assert_eq!(layout.toolbar.reach_text, "Online");

        let mut without = App::for_test();
        let mut machine = fixture::described();
        machine.devices.retain(|d| d.interface != "wlp2s0");
        machine.has_wireless = false;
        without.describe(machine, 0);
        without.resize(theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT);
        assert!(compute(&without).toolbar.wireless.is_none());
    }

    #[test]
    fn a_machine_with_no_devices_says_so_where_the_detail_would_be() {
        let mut app = App::for_test();
        app.resize(theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT);
        let layout = compute(&app);
        assert!(layout.sidebar.rows.is_empty());
        assert!(layout.detail.actions.is_empty());
        assert!(layout.detail.networks.is_none());
        assert!(!layout.detail.empty.is_empty());
    }

    #[test]
    fn the_passphrase_sheet_sits_in_the_middle_of_the_window() {
        let mut app = window();
        app.select(0);
        app.focus = Focus::Networks;
        app.network_cursor = 1;
        app.enter();
        let layout = compute(&app);
        let sheet = layout.sheet.expect("the sheet");
        assert_eq!(sheet.heading_text, "Join Neighbour");
        assert!(sheet.area().x > 0 && sheet.area().right() < layout.window.right());
    }

    #[test]
    fn a_window_squeezed_to_nothing_still_lays_out_without_a_negative_box() {
        let mut app = window();
        app.resize(theme::MINIMUM_WIDTH, theme::MINIMUM_HEIGHT);
        let layout = compute(&app);
        for row in &layout.sidebar.rows {
            assert!(row.area.width >= 0 && row.area.height >= 0);
        }
        for fact in &layout.detail.facts {
            assert!(fact.area.width >= 0 && fact.reading.width >= 0);
        }
        if let Some(networks) = &layout.detail.networks {
            for row in &networks.rows {
                assert!(row.name.width >= 0 && row.detail.width >= 0);
            }
        }
    }
}
