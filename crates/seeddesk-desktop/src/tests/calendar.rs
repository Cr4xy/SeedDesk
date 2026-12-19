/// A desktop whose bar clock has already read a time, which is the only
/// state a calendar can be opened from.
fn ticked_desk_state() -> DesktopState {
    let mut state = desk_state();
    update_generation_state(&mut state, |generation| {
        generation.clock = Some(evening_time());
    });
    migrate_state(state)
}

fn desk_clock_box() -> Rect {
    bar_status(desk_shell())
        .clock
        .expect("a full width bar reserves a clock box")
}

fn desk_calendar_layout() -> CalendarLayout {
    calendar_layout(desk_shell()).expect("a full width bar has room for the calendar")
}

fn open_calendar_panel(state: DesktopState) -> DesktopState {
    let (state, action) = press_in(state, desk_clock_box());
    assert_eq!(action, DesktopAction::None);
    assert!(
        calendar_state(&state).is_some(),
        "the bar clock must open the calendar"
    );
    state
}

fn on_view(state: &DesktopState) -> (i32, u8) {
    let calendar = calendar_state(state).expect("the calendar must be open");
    (calendar.year, calendar.month)
}

#[test]
fn weekdays_are_counted_from_monday() {
    for (year, month, day, index) in [
        (2026, 8, 1, 5),
        (2026, 8, 4, 1), // the Tuesday the bar clock reads
        (2026, 8, 31, 0),
        (2026, 2, 1, 6),
        (2024, 2, 1, 3),
        (2000, 3, 1, 2), // a leap century
        (1, 1, 1, 0),
        (9999, 12, 1, 2),
    ] {
        assert_eq!(
            weekday_index(year, month, day),
            index,
            "{year:04}-{month:02}-{day:02} must fall in column {index}"
        );
    }
}

#[test]
fn february_takes_the_length_the_gregorian_rule_gives_it() {
    assert_eq!(days_in_month(2024, 2), 29);
    assert_eq!(days_in_month(2025, 2), 28);
    assert_eq!(days_in_month(1900, 2), 28, "a century is not a leap year");
    assert_eq!(days_in_month(2000, 2), 29, "but every fourth century is");
    for (month, length) in [(1, 31), (4, 30), (6, 30), (9, 30), (11, 30), (12, 31)] {
        assert_eq!(days_in_month(2026, month), length);
    }
}

#[test]
fn the_grid_runs_monday_to_sunday_and_the_neighbours_fill_it_out() {
    let days = calendar_days(2026, 8);
    assert_eq!(
        days.len(),
        usize::try_from(CALENDAR_COLUMNS * CALENDAR_ROWS).unwrap()
    );
    let day = |index: usize| days[index].expect("a month in the middle of the range fills");
    assert_eq!(
        day(0),
        CalendarDay {
            year: 2026,
            month: 7,
            day: 27,
            inside: false
        }
    );
    assert_eq!(day(4).day, 31, "July's last day sits beside August's first");
    assert_eq!(
        day(5),
        CalendarDay {
            year: 2026,
            month: 8,
            day: 1,
            inside: true
        }
    );
    assert_eq!(day(35).day, 31);
    assert!(day(35).inside);
    assert_eq!(
        day(36),
        CalendarDay {
            year: 2026,
            month: 9,
            day: 1,
            inside: false
        }
    );
    assert_eq!(
        days.iter()
            .flatten()
            .filter(|day| day.inside)
            .map(|day| day.day)
            .collect::<Vec<_>>(),
        (1..=31).collect::<Vec<_>>(),
        "every day of the month must stand in the grid exactly once, in order"
    );
    for (index, day) in days.iter().flatten().enumerate() {
        assert_eq!(
            weekday_index(day.year, day.month, i32::from(day.day)),
            i32::try_from(index).unwrap() % CALENDAR_COLUMNS,
            "cell {index} must carry a date of the weekday its column names"
        );
    }
}

#[test]
fn a_month_that_starts_on_a_monday_leads_with_no_neighbour() {
    let days = calendar_days(2026, 6);
    assert_eq!(days[0].unwrap().day, 1);
    assert!(days[0].unwrap().inside);
    assert_eq!(days[41].unwrap().month, 7);
    assert_eq!(days[41].unwrap().day, 12);
}

#[test]
fn only_the_end_of_the_range_leaves_a_cell_without_a_date() {
    // Year 1 opens on a Monday, so the first month the calendar shows
    // needs no leading cell and the month trailing it is one it has.
    assert!(calendar_days(CALENDAR_MIN_YEAR, 1)
        .iter()
        .all(Option::is_some));
    // December 9999 starts on a Wednesday and runs 31 days, so the two
    // leading cells still come from November and everything after the
    // month itself has nowhere to come from.
    let last = calendar_days(CALENDAR_MAX_YEAR, 12);
    assert!(last[..33].iter().all(Option::is_some));
    assert!(
        last[33..].iter().all(Option::is_none),
        "the last month the calendar shows has no month to trail it"
    );
}

#[test]
fn the_calendar_stands_directly_above_the_clock_that_opens_it() {
    let layout = desk_calendar_layout();
    let clock = desk_clock_box();
    assert_eq!(layout.panel.right(), clock.right());
    assert_eq!(layout.panel.bottom(), bar_rect(shell(desk_output())).y);
    assert!(layout.panel.x >= desk_output().x);
    for box_rectangle in [
        layout.previous,
        layout.title,
        layout.next,
        layout.weekdays,
        layout.grid,
    ] {
        assert!(
            rectangle_fits(box_rectangle, layout.panel),
            "{box_rectangle:?} must stay inside the panel"
        );
    }
    assert_eq!(layout.previous.right(), layout.title.x);
    assert_eq!(layout.title.right(), layout.next.x);
    assert_eq!(
        calendar_cell(layout.grid, 0).x,
        calendar_column(layout.weekdays, 0).x,
        "Monday's heading must stand over Monday's column"
    );
    assert_eq!(
        calendar_cell(layout.grid, 41).right(),
        layout.grid.right(),
        "the last cell must close the grid"
    );
    for index in 0..CALENDAR_COLUMNS * CALENDAR_ROWS {
        assert!(rectangle_fits(
            calendar_cell(layout.grid, index),
            layout.grid
        ));
    }
}

#[test]
fn the_clock_opens_the_calendar_on_the_month_it_reads() {
    let state = open_calendar_panel(ticked_desk_state());
    assert_eq!(on_view(&state), (2026, 8));
    assert_eq!(calendar_state(&state).unwrap().output, 0);
}

#[test]
fn a_clock_press_toggles_the_calendar_and_closes_the_menu() {
    let state = open_calendar_panel(open_desk_menu(ticked_desk_state()));
    assert_eq!(
        open_menu_output(&state),
        None,
        "opening the calendar must close the menu"
    );
    let (state, _) = press_in(state, desk_clock_box());
    assert!(
        calendar_state(&state).is_none(),
        "pressing the same clock again must close the calendar"
    );
}

#[test]
fn a_clock_that_has_never_ticked_opens_nothing() {
    let state = desk_state();
    assert_eq!(owned_generation_state(&state).clock, None);
    let (state, action) = press_in(state, desk_clock_box());
    assert_eq!(action, DesktopAction::None);
    assert!(
        calendar_state(&state).is_none(),
        "there is no month to show before the first tick"
    );
}

#[test]
fn the_arrows_step_the_calendar_through_the_months() {
    let mut state = open_calendar_panel(ticked_desk_state());
    let layout = desk_calendar_layout();
    for expected in [(2026, 9), (2026, 10), (2026, 11), (2026, 12), (2027, 1)] {
        let (stepped, action) = press_in(state, layout.next);
        assert_eq!(action, DesktopAction::None);
        assert_eq!(on_view(&stepped), expected);
        state = stepped;
    }
    for expected in [(2026, 12), (2026, 11)] {
        let (stepped, _) = press_in(state, layout.previous);
        assert_eq!(on_view(&stepped), expected);
        state = stepped;
    }
    assert_eq!(
        owned_generation_state(&state).clock,
        Some(evening_time()),
        "stepping the view must not touch the reading the bar shows"
    );
}

#[test]
fn the_calendar_stops_at_both_ends_of_the_years_it_shows() {
    assert_eq!(stepped_month(CALENDAR_MAX_YEAR, 12, true), None);
    assert_eq!(stepped_month(CALENDAR_MIN_YEAR, 1, false), None);
    assert_eq!(
        stepped_month(CALENDAR_MAX_YEAR, 11, true),
        Some((CALENDAR_MAX_YEAR, 12))
    );
    let mut state = open_calendar_panel(ticked_desk_state());
    update_generation_state(&mut state, |generation| {
        generation.calendar = Some(Calendar {
            identity: SurfaceIdentity::new(),
            output: 0,
            year: CALENDAR_MAX_YEAR,
            month: 12,
        });
    });
    let (state, action) = press_in(state, desk_calendar_layout().next);
    assert_eq!(action, DesktopAction::None);
    assert_eq!(
        on_view(&state),
        (CALENDAR_MAX_YEAR, 12),
        "an arrow with nowhere to go must leave the view standing"
    );
}

#[test]
fn a_press_on_the_view_keeps_the_calendar_and_one_outside_closes_it() {
    let state = open_calendar_panel(ticked_desk_state());
    let (state, action) = press_in(state, calendar_cell(desk_calendar_layout().grid, 8));
    assert_eq!(action, DesktopAction::None);
    assert_eq!(
        on_view(&state),
        (2026, 8),
        "a day answers nothing and moves nothing"
    );
    let (state, _) = press_at(state, 20.0, 20.0);
    assert!(calendar_state(&state).is_none());
}

#[test]
fn the_calendar_and_the_settings_panel_never_stand_together() {
    let state = open_settings_panel(open_calendar_panel(ticked_desk_state()));
    assert!(calendar_state(&state).is_none());
    let state = open_calendar_panel(state);
    assert!(settings_state(&state).is_none());
}

#[test]
fn locking_the_desktop_closes_the_calendar() {
    let state = open_desk_menu(open_calendar_panel(ticked_desk_state()));
    let position = desk_menu_footer_center("Lock");
    let (state, _) = press_at(state, position.x, position.y);
    assert!(owned_generation_state(&state).locked());
    assert!(calendar_state(&state).is_none());
}

#[test]
fn the_calendar_scene_passes_broker_migration_validation() {
    let before = ticked_desk_state();
    let state = open_calendar_panel(before.clone());
    let layout = desk_calendar_layout();
    assert!(
        state.scene.iter().any(|element| {
            element.rectangle == SceneRect::from_logical(layout.panel)
                && element.rgba == panel_rgba()
                && element.pointer_opaque
        }),
        "the calendar must claim its own pointer input"
    );
    validate_migration(&before, &state)
        .expect("the calendar scene must pass broker migration validation");
    // An element covers the calendar when its own box holds the whole
    // panel. That is measured on the scene grid, because the grid is the
    // space every element is placed in.
    let panel = SceneRect::from_logical(layout.panel);
    for element in &state.scene {
        let covers = i64::from(element.rectangle.x) <= i64::from(panel.x)
            && i64::from(element.rectangle.y) <= i64::from(panel.y)
            && element.rectangle.right() >= panel.right()
            && element.rectangle.bottom() >= panel.bottom();
        assert!(
            !covers || element.rgba == panel_rgba(),
            "nothing may cover the open calendar"
        );
    }
}

#[test]
fn the_open_calendar_outranks_window_borders() {
    let mut state = ticked_desk_state();
    let layout = desk_calendar_layout();
    state.windows[1].rectangle = rect(layout.panel.x, layout.panel.y, 400, 300);
    state.pointer = pt(
        f64::from(layout.panel.x) + 1.0,
        f64::from(layout.panel.y) + 40.0,
    );
    assert!(
        resize_zone_at(&state).is_some(),
        "the border arms while nothing covers it"
    );
    let state = open_calendar_panel(state);
    assert_eq!(
        resize_zone_at(&state),
        None,
        "the open calendar must claim the border band it covers"
    );
}

#[test]
fn today_is_the_one_armed_cell() {
    let state = open_calendar_panel(ticked_desk_state());
    let layout = desk_calendar_layout();
    let armed = state
        .scene
        .iter()
        .filter(|element| {
            element.rgba == button_armed_rgba() && element.rectangle.fits(layout.grid)
        })
        .collect::<Vec<_>>();
    // `2026-08-01` is a Saturday, so the fourth is the ninth cell.
    assert_eq!(
        armed
            .iter()
            .map(|element| element.rectangle)
            .collect::<Vec<_>>(),
        vec![SceneRect::from_logical(calendar_cell(layout.grid, 8))],
        "exactly the cell the bar clock reads must be armed"
    );
    // Stepping away from today's month leaves nothing armed but the
    // neighbouring days it still shows.
    let (state, _) = press_in(state, layout.next);
    let (state, _) = press_in(state, layout.next);
    assert!(
        !state.scene.iter().any(|element| {
            element.rgba == button_armed_rgba() && element.rectangle.fits(layout.grid)
        }),
        "a month that does not contain today must arm nothing"
    );
}

#[test]
fn the_clock_lights_only_where_it_can_open_a_calendar() {
    let mut state = ticked_desk_state();
    let clock = desk_clock_box();
    state.pointer = pt(
        f64::from(clock.x + clock.width / 2),
        f64::from(clock.y + clock.height / 2),
    );
    let state = migrate_state(state);
    assert!(
        state.scene.iter().any(
            |element| element.rectangle == SceneRect::from_logical(clock)
                && element.rgba == button_hover_rgba()
        ),
        "the clock must light like every other bar control it acts like"
    );
    // An output with a clock but no room for the panel keeps a readout
    // that neither lights nor answers.
    let cramped = rect(0, 0, 1280, 220);
    assert!(bar_status(shell(cramped)).clock.is_some());
    assert!(calendar_layout(shell(cramped)).is_none());
    let mut state = ticked_desk_state();
    state.outputs = vec![cramped];
    rehome_displays(&mut state);
    let clock = bar_status(shell(cramped)).clock.unwrap();
    state.pointer = pt(
        f64::from(clock.x + clock.width / 2),
        f64::from(clock.y + clock.height / 2),
    );
    let state = migrate_state(state);
    assert!(
        !state
            .scene
            .iter()
            .any(|element| element.rgba == button_hover_rgba()),
        "a clock with no calendar behind it must not offer one"
    );
    assert_eq!(clock_box_at(&state), None);
    let (state, _) = press_in(state, clock);
    assert!(calendar_state(&state).is_none());
}

#[test]
fn migration_closes_a_calendar_it_can_no_longer_show() {
    let mut state = open_calendar_panel(ticked_desk_state());
    state.outputs.clear();
    state.displays.clear();
    assert!(calendar_state(&migrate_state(state)).is_none());

    // A stored view the panel could never have been stepped to is not one
    // it repairs; it is one it drops.
    for stored in [
        Calendar {
            identity: SurfaceIdentity::new(),
            output: 0,
            year: 2026,
            month: 13,
        },
        Calendar {
            identity: SurfaceIdentity::new(),
            output: 0,
            year: 0,
            month: 1,
        },
        Calendar {
            identity: SurfaceIdentity::new(),
            output: 4,
            year: 2026,
            month: 8,
        },
    ] {
        let mut state = ticked_desk_state();
        update_generation_state(&mut state, |generation| {
            generation.calendar = Some(stored);
        });
        assert!(
            calendar_state(&migrate_state(state)).is_none(),
            "a stored calendar of {stored:?} must be dropped"
        );
    }
}

#[test]
fn a_restored_calendar_survives_the_generation_it_was_opened_under() {
    let state = open_calendar_panel(ticked_desk_state());
    let response = restore(state);
    let state = expect_restored(response);
    assert_eq!(on_view(&state), (2026, 8));
}

#[test]
fn every_calendar_label_is_covered_by_the_body_font_and_fits_its_box() {
    let layout = desk_calendar_layout();
    for month in 1..=12u8 {
        let title = month_label(2026, month);
        assert!(
            title
                .chars()
                .all(|character| shell_font().lookup_glyph_index(character) != 0),
            "calendar title {title:?} must be fully renderable by the body font"
        );
        assert!(
            text_width(body_font(), &title) <= layout.title.width,
            "calendar title {title:?} must fit between the stepping arrows"
        );
    }
    assert!(
        text_width(body_font(), &month_label(CALENDAR_MAX_YEAR, 9)) <= layout.title.width,
        "the widest year the calendar shows must fit too"
    );
    for heading in CALENDAR_WEEKDAY_NAMES {
        assert!(
            heading
                .chars()
                .all(|character| shell_font().lookup_glyph_index(character) != 0),
            "weekday heading {heading:?} must be fully renderable by the body font"
        );
        assert!(
            text_width(body_font(), heading) <= calendar_cell_width(),
            "weekday heading {heading:?} must fit the column it names"
        );
    }
    for day in 1..=31 {
        assert!(
            text_width(body_font(), &day.to_string()) <= calendar_cell_width(),
            "day {day} must fit its cell"
        );
    }
    // A row shorter than one line of text centers that line outside
    // itself, and `push_centered_text` drops what it cannot fit.
    for (row, name) in [
        (calendar_cell_height(), "a day cell"),
        (calendar_weekday_height(), "a weekday heading"),
        (calendar_header_height(), "the header"),
    ] {
        assert!(
            body_font().line_height <= row,
            "{name} must be tall enough for the line it carries"
        );
    }
}

#[test]
fn the_calendar_draws_every_day_it_holds() {
    let state = open_calendar_panel(ticked_desk_state());
    let layout = desk_calendar_layout();
    for index in 0..CALENDAR_COLUMNS * CALENDAR_ROWS {
        let cell = calendar_cell(layout.grid, index);
        assert!(
            state.scene.iter().any(|element| {
                !element.pointer_opaque && element.rgba[3] != 255 && element.rectangle.fits(cell)
            }),
            "cell {index} must carry a drawn day"
        );
    }
    for column in 0..CALENDAR_COLUMNS {
        let heading = calendar_column(layout.weekdays, column);
        assert!(
            state.scene.iter().any(|element| {
                element.rectangle.fits(heading)
                    && element.rgba[..3]
                        .iter()
                        .all(|channel| *channel <= element.rgba[3])
            }),
            "column {column} must carry a drawn heading"
        );
    }
}
