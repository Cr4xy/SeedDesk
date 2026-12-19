use super::*;
use crate::gate_runners::{
    Details, ListedServer, Readiness, ServerRow, ServerState, ServersReading,
};
use crate::tests_prelude::*;

fn readiness(state: ServerState) -> Readiness {
    Readiness {
        state,
        checked_unix: 1_767_268_800,
        vm_jobs: state == ServerState::Ready,
        cpus: Some(32),
        memory_bytes: Some(64 << 30),
        free_disk_bytes: Some(512 << 30),
    }
}

fn row(alias: &str, state: Option<ServerState>, details: DetailsAnswer) -> ServerRow {
    ServerRow {
        listed: ListedServer::new(alias),
        readiness: state.map(readiness),
        details,
    }
}

fn every_row() -> Vec<ServerRow> {
    let mut off = row(
        "spare-runner",
        Some(ServerState::Ready),
        DetailsAnswer::NotYet,
    );
    off.listed.enabled = false;
    off.listed.cpu_target_percent = 60;
    vec![
        row(
            "builder",
            Some(ServerState::NeedsSshLogin),
            DetailsAnswer::Known(Details {
                root_command: "ssh builder true".to_owned(),
                problems: vec!["SSH login required: https://login.tailscale.com/a/one".to_owned()],
                notes: Vec::new(),
            }),
        ),
        row("rack-node-2", None, DetailsAnswer::NotYet),
        row("lab-ready", Some(ServerState::Ready), DetailsAnswer::NotYet),
        row(
            "old-box",
            Some(ServerState::Unreachable),
            DetailsAnswer::Known(Details {
                root_command: String::new(),
                problems: vec![
                    "Non-interactive SSH failed. Check that `ssh old-box true` works without a password."
                        .to_owned(),
                    "Connection timed out.".to_owned(),
                    "Host unreachable.".to_owned(),
                ],
                notes: vec!["Retrying automatically.".to_owned()],
            }),
        ),
        row(
            "far-away",
            Some(ServerState::Unreachable),
            DetailsAnswer::Unavailable("the scheduler service is not running".to_owned()),
        ),
        off,
        row(
            "buildhost",
            Some(ServerState::NeedsSshLogin),
            DetailsAnswer::Known(Details {
                root_command: "ssh buildhost true".to_owned(),
                problems: vec!["SSH login required: https://login.tailscale.com/a/two".to_owned()],
                notes: Vec::new(),
            }),
        ),
    ]
}

fn panel(rows: Vec<ServerRow>) -> SettingsPanel {
    SettingsPanel {
        page: SettingsPage::Servers,
        servers: ServersPanel {
            reading: Some(ServersReading {
                rows,
                list_error: None,
            }),
            selected_command: Some("builder".to_owned()),
            ..ServersPanel::default()
        },
        ..SettingsPanel::default()
    }
}

fn overlaps(left: Area, right: Area) -> bool {
    left.x < right.x + right.width
        && right.x < left.x + left.width
        && left.y < right.y + right.height
        && right.y < left.y + left.height
}

fn inside(inner: Area, outer: Area) -> bool {
    inner.x >= outer.x
        && inner.y >= outer.y
        && inner.x + inner.width <= outer.x + outer.width
        && inner.y + inner.height <= outer.y + outer.height
}

fn centre(area: Area) -> (f64, f64) {
    (
        f64::from(area.x) + f64::from(area.width) / 2.0,
        f64::from(area.y) + f64::from(area.height) / 2.0,
    )
}

fn control_area(place: &ServerRowLayout, control: ServerControl) -> Area {
    match control {
        ServerControl::Lower(_) => place.lower,
        ServerControl::Raise(_) => place.raise,
        ServerControl::Toggle(_) => place.toggle,
        ServerControl::Folder(_) => place.folder,
        ServerControl::Remove(_) => place.remove,
        ServerControl::Command(_) => place.command,
        ServerControl::Copy(_) => place.copy,
        other => panic!("{other:?} is not on a row"),
    }
}

fn paint(
    font: &Font,
    settings: &SettingsPanel,
    (width, height, sidebar, content_top): (i32, i32, i32, i32),
    label: &str,
) {
    let mut pixels = vec![0_u8; width as usize * height as usize * 4];
    let mut canvas = Canvas::over(&mut pixels, width, height, 1.0);
    fill(&mut canvas, window_background_color());
    let sheet = settings_page_layout(font, sidebar, width, height, content_top, settings);
    canvas.clipped(sheet.viewport, |canvas| {
        render_settings_tabs(
            canvas,
            font,
            sidebar,
            width,
            sheet.tabs_top,
            SettingsPage::Servers,
        );
        render_servers_settings(
            canvas,
            width,
            height,
            font,
            sidebar,
            settings,
            true,
            sheet.page_top.max(sheet.viewport.y),
        );
    });
    if let Some(bar) = sheet.scrollbar {
        draw_scrollbar(&mut canvas, bar);
    }
    crate::frontend::headless::frames::keep(
        label,
        &pixels,
        u32::try_from(width).unwrap(),
        u32::try_from(height).unwrap(),
    );
}

/// Verifies across window sizes, text scales, and presence of a top notice that row controls stay
/// non-overlapping and reachable, scrolled-away controls reject hits, and snapshots are saved for
/// visual inspection.
#[test]
fn every_row_keeps_its_controls_apart_and_inside_at_every_window_size() {
    use seeddesk_ui::appearance::{self, Snapshot, TextSize};
    let font = test_font();
    let notice =
        "The gate runner service stopped answering; SeedDesk starts it again within a minute.";
    for size in TextSize::CHECKED {
        let mut snapshot = Snapshot::default();
        snapshot.preferences.text_size = size;
        appearance::adopt(snapshot);
        for shown_notice in [None, Some(notice)] {
            for (label, width, height, sidebar) in [
                ("roomy", 1400, 900, DEFAULT_SIDEBAR_WIDTH),
                ("smallest", 640, 480, DEFAULT_SIDEBAR_WIDTH),
                ("narrow-content", 900, 700, 420),
            ] {
                let case = format!(
                    "{label}-{}{}",
                    size.percent(),
                    if shown_notice.is_some() {
                        "-notice"
                    } else {
                        ""
                    }
                );
                let content_top = conversation_top(&font, shown_notice, sidebar, width);
                let surface =
                    crate::ContentViewport::new(sidebar, width, height, content_top, i32::MAX);
                let height = surface.map_or(height, |layout| layout.page_height + layout.origin);
                let content_top = content_top + surface.map_or(0, |layout| layout.origin);
                let mut settings = panel(every_row());
                settings.page_scroll = i32::MAX;
                let sheet =
                    settings_page_layout(&font, sidebar, width, height, content_top, &settings);
                let page_top = sheet.page_top.max(sheet.viewport.y);
                let layout = servers_layout(sidebar, width, height, page_top, &settings.servers);
                assert!(layout.viewport.height > 0, "{case}: room for the page");
                assert_eq!(
                    layout.controls_below,
                    manager_content_column(sidebar, width).1 < seeddesk_ui::appearance::metric(560),
                    "{case}"
                );
                assert!(
                    layout.max_scroll() > 0,
                    "{case}: seven rows outgrow every window here"
                );
                assert!(
                    layout.scrollbar.x + scrollbar_width() <= width,
                    "{case}: the scrollbar stands inside the window"
                );
                let rows = settings.servers.rows().len();
                for index in 0..rows {
                    let place = layout.row(index);
                    let controls = [
                        ServerControl::Lower(index),
                        ServerControl::Raise(index),
                        ServerControl::Toggle(index),
                        ServerControl::Folder(index),
                        ServerControl::Remove(index),
                        ServerControl::Command(index),
                        ServerControl::Copy(index),
                    ];
                    let mut drawn: Vec<_> = controls
                        .iter()
                        .map(|&control| control_area(&place, control))
                        .collect();
                    drawn.push(place.value);
                    for (at, area) in drawn.iter().enumerate() {
                        assert!(inside(*area, place.row), "{case}: {area:?} leaves its row");
                        for other in &drawn[at + 1..] {
                            assert!(
                                !overlaps(*area, *other),
                                "{case}: {area:?} covers {other:?}"
                            );
                        }
                    }
                    assert!(
                        place.alias_right <= place.lower.x || layout.controls_below,
                        "{case}: the alias stops before the controls"
                    );
                    for control in controls {
                        let wanted = control_area(&place, control);
                        settings.servers.scroll =
                            usize::try_from((wanted.y - layout.viewport.y).max(0)).unwrap();
                        let scrolled =
                            servers_layout(sidebar, width, height, page_top, &settings.servers);
                        let area = control_area(&scrolled.row(index), control);
                        assert!(
                            scrolled.shows_whole(area),
                            "{case}: {control:?} scrolls wholly into view"
                        );
                        let expected = match control {
                            ServerControl::Command(_) | ServerControl::Copy(_)
                                if settings.servers.root_command(index).is_none() =>
                            {
                                None
                            }
                            control => Some(control),
                        };
                        assert_eq!(
                            servers_target(centre(area), &scrolled, &settings.servers),
                            expected,
                            "{case}"
                        );
                    }
                }
                settings.servers.scroll = usize::MAX;
                let end = servers_layout(sidebar, width, height, page_top, &settings.servers);
                assert_eq!(end.scroll, end.max_scroll());
                for (area, control) in [
                    (end.path_field, ServerControl::AliasField),
                    (end.add_button, ServerControl::Add),
                ] {
                    assert!(end.shows_whole(area), "{case}: {control:?} in view");
                    assert_eq!(
                        servers_target(centre(area), &end, &settings.servers),
                        Some(control)
                    );
                }
                assert!(!overlaps(end.path_field, end.add_button));
                // A control whose middle the page scrolled away takes no
                // press there, though its area still lies under that point.
                let mut away = 0;
                for index in 0..rows {
                    let place = end.row(index);
                    for control in [ServerControl::Toggle(index), ServerControl::Remove(index)] {
                        let (x, y) = centre(control_area(&place, control));
                        if !end.viewport.contains(x, y) {
                            away += 1;
                            assert_eq!(
                                servers_target((x, y), &end, &settings.servers),
                                None,
                                "{case}: {control:?} scrolled away"
                            );
                        }
                    }
                }
                if label == "smallest" {
                    assert!(away > 0, "{case}: the first row scrolled away");
                }
                if label == "smallest" || (label == "roomy" && size == TextSize::default()) {
                    let window = (width, height, sidebar, content_top);
                    settings.servers.scroll = 0;
                    paint(&font, &settings, window, &case);
                    settings.servers.scroll = usize::MAX;
                    settings.error = Some(crate::frontend::notice::Notice::raw(
                        "old-box is no longer listed.".to_owned(),
                    ));
                    paint(&font, &settings, window, &format!("{case}-end"));
                }
            }
        }
    }
    appearance::adopt(Snapshot::default());
}

#[test]
fn a_short_list_shows_whole_with_the_field_at_the_foot() {
    let settings = panel(every_row()[..2].to_vec());
    let page_top = settings_page_content_top(DEFAULT_SIDEBAR_WIDTH, 1400, content_top());
    let layout = servers_layout(
        DEFAULT_SIDEBAR_WIDTH,
        1400,
        900,
        page_top,
        &settings.servers,
    );
    assert_eq!(layout.max_scroll(), 0);
    assert_eq!(layout.path_field.y + layout.path_field.height, 900 - 28);
    assert!(layout.row(1).row.y + layout.row(1).row.height < layout.error_baseline() - 12);
    assert_eq!(layout.scrollbar.thumb(), None, "no scrollbar is drawn");
}

#[test]
fn every_settings_tab_shows_its_whole_name_at_the_smallest_window() {
    use seeddesk_ui::appearance::{self, Snapshot, TextSize};
    let font = test_font();
    for size in TextSize::CHECKED {
        let mut snapshot = Snapshot::default();
        snapshot.preferences.text_size = size;
        appearance::adopt(snapshot);
        for width in [640, 900, 1400] {
            let top = content_top();
            let tabs = settings_tabs_layout(DEFAULT_SIDEBAR_WIDTH, width, top);
            let (left, column) = manager_content_column(DEFAULT_SIDEBAR_WIDTH, width);
            let row = tabs.tabs();
            assert_eq!(
                row[4].0,
                SettingsPage::Servers,
                "the Servers tab stands last"
            );
            for (at, (_, name, area)) in row.iter().enumerate() {
                let case = format!("{}% at {width}: {name}", size.percent());
                assert!(
                    area.x >= left && area.x + area.width <= left + column,
                    "{case}"
                );
                let measured = text_width(&font, name, seeddesk_ui::appearance::text_pixels(12.0));
                assert!(
                    measured <= (area.width - 10) as f32,
                    "{case}: {measured} wide in a {} wide tab",
                    area.width
                );
                for (_, _, other) in &row[at + 1..] {
                    assert!(!overlaps(*area, *other), "{case}");
                    assert!(
                        other.y > area.y || (other.y == area.y && other.x > area.x),
                        "{case}: reading order"
                    );
                }
            }
            assert_eq!(
                settings_page_content_top(DEFAULT_SIDEBAR_WIDTH, width, top),
                tabs.bottom() + SETTINGS_TAB_BOTTOM_GAP
            );
            if width == 1400 {
                assert!(
                    row.iter().all(|(_, _, area)| area.y == top
                        && area.width == seeddesk_ui::appearance::metric(132)),
                    "a roomy window keeps one row of equal tabs"
                );
            }
        }
    }
    appearance::adopt(Snapshot::default());
}

/// Words for what is known and for what is not: a state that is not known
/// yet is said to be so, and the service's absence is told, never shown as
/// nothing wrong.
#[test]
fn every_row_says_where_its_server_stands() {
    let rows = every_row();
    let lines: Vec<_> = rows.iter().map(server_state_line).collect();
    assert_eq!(
        lines,
        [
            ("Needs SSH login".to_owned(), Tone::Attention),
            ("Not checked yet".to_owned(), Tone::Working),
            ("Ready to run Test Jobs".to_owned(), Tone::Good),
            ("Cannot be reached over SSH".to_owned(), Tone::Problem),
            ("Cannot be reached over SSH".to_owned(), Tone::Problem),
            ("Disabled: it takes no new jobs".to_owned(), Tone::Quiet),
            ("Needs SSH login".to_owned(), Tone::Attention),
        ]
    );
    for state in ServerState::ALL {
        assert!(!state.words().contains('_'), "{state:?} reads as words");
    }
    assert_eq!(
        server_problem_lines(&rows[4]),
        ["What the last check found cannot be shown: the scheduler service is not running."]
    );
    assert_eq!(root_command(&rows[0]), Some("ssh builder true"));
    assert_eq!(root_command(&rows[2]), None);
    // A server never checked: while the service is away nothing checks it,
    // and while it is turned off nothing does either, which is no problem.
    let mut new = row(
        "new",
        None,
        DetailsAnswer::Unavailable("the scheduler service is not running".to_owned()),
    );
    assert_eq!(
        server_problem_lines(&new),
        ["Nothing can check it now: the scheduler service is not running."]
    );
    new.listed.enabled = false;
    assert_eq!(server_problem_lines(&new), Vec::<String>::new());
    assert_eq!(
        server_detail_line(&new),
        "Not checked: SeedDesk checks it once it is enabled."
    );
}
