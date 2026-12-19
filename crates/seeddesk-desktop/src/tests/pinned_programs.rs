/// The desk fixture carrying windows of programs this desktop can start
/// again, which is what a window has to belong to before a pin is offered
/// for it at all: window 1 is a terminal and window 2 the Mutator.
fn pinnable_state() -> DesktopState {
    let mut state = desk_state();
    state.windows = vec![
        window_at(1, TERMINAL_APPLICATION_ID),
        window_at(2, MUTATOR_APPLICATION_ID),
    ];
    state.focused_window = Some(1);
    migrate_state(state)
}

fn own_pin(application_id: &str) -> PinnedProgram {
    PinnedProgram::Own(application_id.to_owned())
}

#[test]
fn a_file_explorer_window_belongs_to_its_pin_and_pressing_the_pin_starts_it() {
    let _catalog = desktop_file_explorer_catalog();
    let pin = PinnedProgram::Declared(FILE_EXPLORER_APPLICATION_ID.to_owned());
    let mut window = window_at(42, FILE_EXPLORER_APPLICATION_ID);
    window.client_app_id = FILE_EXPLORER_APPLICATION_ID.to_owned();
    assert_eq!(window_program(&window), Some(pin.clone()));
    assert_eq!(
        launch_pinned_program(&mut desk_state(), &pin, desk_shell()),
        expected_launch(
            FILE_EXPLORER_APPLICATION_ID,
            centered_in_work_area(desk_shell(), 1000, 640)
        ),
        "pressing the pin starts the repository File Explorer"
    );
}

fn pinned_state(programs: &[PinnedProgram]) -> DesktopState {
    let mut state = pinnable_state();
    for program in programs {
        pin_program(&mut state, program.clone());
    }
    assert_eq!(pinned_programs(&state), programs);
    migrate_state(state)
}

/// A running SeedTerm and its repository-catalog pin. Broad bar tests retain
/// the test-only own application above, while tests that actually launch a
/// closed terminal must exercise the repository application production uses.
fn pinned_seedterm_state() -> (HeldCatalog, DesktopState, PinnedProgram) {
    let catalog = hold_catalog(vec![catalog_app(SEEDTERM_APPLICATION_ID, 940, 620)]);
    let pin = PinnedProgram::Declared(SEEDTERM_APPLICATION_ID.to_owned());
    let mut state = pinnable_state();
    state.repository_catalog_id.clone_from(&catalog.identity);
    state.windows[0].application_id = Some(SEEDTERM_APPLICATION_ID.to_owned());
    state.windows[0].client_app_id = SEEDTERM_APPLICATION_ID.to_owned();
    pin_program(&mut state, pin.clone());
    let state = migrate_state(state);
    assert_eq!(pinned_programs(&state), vec![pin.clone()]);
    (catalog, state, pin)
}

/// The same desktop with one window closed, which is what the broker
/// reports when a program's last window goes away.
fn without_window(state: &DesktopState, window: u64) -> DesktopState {
    let mut closed = state.clone();
    closed.windows.retain(|candidate| candidate.id != window);
    migrate_state(closed)
}

#[test]
fn a_pinned_programs_place_outlives_every_window_of_it() {
    let state = pinned_state(&[own_pin(TERMINAL_APPLICATION_ID)]);
    assert_eq!(listed_windows(desk_shell(), &state), vec![1, 2]);
    let place = window_button(&state, 1);
    let closed = without_window(&state, 1);
    assert_eq!(
        listed_buttons(desk_shell(), &closed),
        vec![None, Some(2)],
        "the program keeps its button when its last window closes"
    );
    assert_eq!(
        pinned_button(&closed, &own_pin(TERMINAL_APPLICATION_ID)),
        place,
        "the place is the program's, so it stands exactly where its window's button stood"
    );
}

#[test]
fn pressing_a_program_that_is_not_running_starts_it() {
    let (_catalog, state, seedterm_pin) = pinned_seedterm_state();
    let closed = without_window(&state, 1);
    let button = pinned_button(&closed, &seedterm_pin);
    let (state, action) = press_in(closed.clone(), button);
    assert_eq!(
        action,
        expected_launch(
            SEEDTERM_APPLICATION_ID,
            centered_in_work_area(desk_shell(), 940, 620),
        )
        .without_image()
        .with_launch_context(launch_context(0, 1)),
        "the button starts the program it stands for, on the screen it was pressed on"
    );
    assert_eq!(
        state.focused_window, None,
        "no window is switched to, because the one this starts does not exist yet: the \
         frame standing where it will open takes the keyboard out of the window that had it"
    );
    assert_eq!(
        generation_state(&state).launches.waiting.len(),
        1,
        "and that frame is what the launch is answered with"
    );
}

/// A closed program and a minimised window are still available controls.
/// Their expanded labels must read as text, even though their quiet inks
/// also serve disabled controls elsewhere in the shell.
#[test]
fn paper_keeps_available_bar_labels_readable_and_actionable() {
    use seeddesk_ui::appearance::{self as visual, Snapshot, TextSize};
    let _restore = AppearanceGuard::capture();
    let _clock = StableTargetClock::new();
    for size in TextSize::CHECKED {
        for contrast in [false, true] {
            let mut snapshot = Snapshot::default();
            snapshot.preferences.theme =
                seeddesk_ui::appearance::theme::ThemeName::new("paper").unwrap();
            snapshot.preferences.text_size = size;
            snapshot.preferences.high_contrast = contrast;
            visual::adopt(snapshot);
            for closed in [true, false] {
                let (_catalog, state, pin) = pinned_seedterm_state();
                let state = if closed {
                    without_window(&state, 1)
                } else {
                    window_request(state, 1, WindowStateRequest::Minimize)
                };
                let chip = if closed {
                    pinned_button(&state, &pin)
                } else {
                    window_button(&state, 1)
                };
                let (mut state, _) = pointer_event(
                    state,
                    DesktopEvent::PointerMotion {
                        position: centre_of(chip),
                    },
                );
                fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
                let _ = advance_motion(&mut state, SETTLED_TRANSITIONS_MICROS);
                refresh_scene(&mut state);
                let button = displayed_window_buttons(&state, 0)
                    .into_iter()
                    .find(|button| button.entry.slot == BarTarget::Pinned(pin.clone()))
                    .expect("the available program has a button");
                assert!(button.available && button.open);
                let content = window_button_content(&button);
                assert!(
                    !content.label.is_empty(),
                    "hover exposes the program's name"
                );
                let profile = format!(
                    "paper-bar-{}-text-{}{}",
                    if closed { "closed" } else { "minimised" },
                    size.percent(),
                    if contrast { "-contrast" } else { "" }
                );
                style_gallery::keep_scene(&state, &profile);
                let picture = style_gallery::scene_picture(&state);
                let pixel = |x: i32, y: i32| -> [u8; 3] {
                    picture.pixels[(y as usize * picture.width + x as usize) * 4..][..3]
                        .try_into()
                        .unwrap()
                };
                let ground = pixel(button.rectangle.x + 1, button.rectangle.y + 1);
                // Only the label area: a darker icon or border cannot make
                // unreadable letters pass. Use the actual composed pixels,
                // including the text painter's high-contrast presentation.
                let mut strongest: f64 = 1.0;
                for y in content.label_y..content.label_y + body_font().line_height {
                    for x in content.label_x..button.rectangle.right() - window_button_padding() {
                        strongest = strongest.max(visual::contrast_ratio(pixel(x, y), ground));
                    }
                }
                assert!(
                    strongest >= 4.5,
                    "{profile}: label reaches only {strongest:.2}:1"
                );
                let (after, action) = press_in(state, button.rectangle);
                if closed {
                    assert!(
                        matches!(action, DesktopAction::LaunchApplication { application_id, .. }
                        if application_id == SEEDTERM_APPLICATION_ID)
                    );
                } else {
                    assert_eq!(after.focused_window, Some(1));
                    assert!(presentation(&after, 1).shown);
                }
            }
        }
    }
}

#[test]
fn a_pinned_program_gathers_its_windows_at_its_own_place() {
    let state = pinned_state(&[own_pin(MUTATOR_APPLICATION_ID)]);
    assert_eq!(
        listed_places(desk_shell(), &state),
        vec![vec![2], vec![1]],
        "a pinned program stands where it was pinned, ahead of the windows"
    );
    let mut grown = state.clone();
    grown.windows.push(window_at(3, MUTATOR_APPLICATION_ID));
    let grown = migrate_state(grown);
    assert_eq!(
        listed_places(desk_shell(), &grown),
        vec![vec![2, 3], vec![1]],
        "a second window of a pinned program joins that program's own place \
         instead of taking a second place beside it"
    );
    let closed = without_window(&grown, 1);
    assert_eq!(
        listed_places(desk_shell(), &closed),
        vec![vec![2, 3]],
        "a program with windows open carries no dark button beside them"
    );
}

#[test]
fn a_bar_that_is_already_full_of_pinned_programs_takes_no_more() {
    let mut state = pinnable_state();
    for index in 0..MAX_PINNED_PROGRAMS {
        pin_program(
            &mut state,
            PinnedProgram::Declared(format!("program-{index}")),
        );
    }
    assert_eq!(pinned_programs(&state).len(), MAX_PINNED_PROGRAMS);
    pin_program(&mut state, own_pin(TERMINAL_APPLICATION_ID));
    assert_eq!(
        pinned_programs(&state).len(),
        MAX_PINNED_PROGRAMS,
        "the durable state the broker must read back whole is bounded, so this list is"
    );
    reveal_bar_target(&mut state, 0, &BarTarget::Window(1));
    let (state, _) = right_press_in(state.clone(), window_button(&state, 1));
    assert_eq!(
        menu_labels(&shown_menu(&state)),
        [
            "Minimize",
            "Maximize",
            "Fullscreen",
            "Keep above other windows",
            "Show on all desktops",
            "Send to the scratchpad",
            "Make a tab of the window before",
            "Always open this program like this",
            "Always automatically start like this",
            "Move to desktop 2",
            "Move to desktop 3",
            "Move to desktop 4",
            "Close"
        ],
        "and a full bar offers no entry that would do nothing"
    );
    assert!(
        serde_json::to_vec(&state.persistent_state)
            .expect("the durable state serializes")
            .len()
            < seeddesk_core::desktop_protocol::MAX_PERSISTENT_STATE_BYTES,
        "a bar full of pinned programs must still be a state the broker accepts"
    );
}

#[test]
fn a_scrolling_strip_keeps_dark_buttons_and_every_window() {
    let mut state = pinned_state(&[own_pin(TERMINAL_APPLICATION_ID)]);
    let capacity = strip_capacity(BarEdge::Bottom, desk_strip());
    state.windows = (2..=u64::try_from(capacity).expect("a capacity fits u64") + 1)
        .map(|id| lone_window_at(id, MUTATOR_APPLICATION_ID))
        .collect();
    state.focused_window = Some(2);
    let state = migrate_state(state);
    assert!(
        !state
            .windows
            .iter()
            .any(|window| window_program(window) == Some(own_pin(TERMINAL_APPLICATION_ID))),
        "the fixture must leave the pinned program with nothing running"
    );
    let listed = listed_buttons(desk_shell(), &state);
    assert_eq!(listed.len(), capacity);
    assert_eq!(bar_entries(&state).len(), capacity + 1);
    assert_eq!(
        listed.first(),
        Some(&None),
        "the pinned launcher keeps its logical place"
    );
    let mut state = state;
    set_bar_first(&mut state, 0, usize::MAX);
    assert!(displayed_window_buttons(&state, 0)
        .iter()
        .any(|button| button.entry.windows.contains(&(capacity as u64 + 1))));
}

#[test]
fn dragging_a_pinned_program_moves_it_among_the_pinned_ones() {
    let state = pinned_state(&[
        own_pin(TERMINAL_APPLICATION_ID),
        own_pin(MUTATOR_APPLICATION_ID),
    ]);
    assert_eq!(listed_windows(desk_shell(), &state), vec![1, 2]);
    let start = centre_of(window_button(&state, 1));
    let (pressed, _) = pointer_down_at(state, start.x, start.y);
    let over_two = centre_of(window_button(&pressed, 2));
    assert_eq!(
        bar_button_drag_state(&pressed),
        Some(BarButtonDrag {
            slot: BarTarget::Pinned(own_pin(TERMINAL_APPLICATION_ID)),
            button: RESIZE_BUTTON,
            output: 0,
        }),
        "a press on a pinned program's button carries the program, not the window"
    );
    let (dragged, _) = pointer_event(pressed, DesktopEvent::PointerMotion { position: over_two });
    assert_eq!(
        pinned_programs(&dragged),
        vec![
            own_pin(MUTATOR_APPLICATION_ID),
            own_pin(TERMINAL_APPLICATION_ID)
        ],
        "the drag reorders the pinned programs themselves, which outlives the session"
    );
    assert_eq!(listed_windows(desk_shell(), &dragged), vec![2, 1]);
}

#[test]
fn a_window_dragged_at_the_pinned_programs_stops_at_the_boundary() {
    let mut state = pinned_state(&[own_pin(TERMINAL_APPLICATION_ID)]);
    state
        .windows
        .push(lone_window_at(3, MUTATOR_APPLICATION_ID));
    let state = migrate_state(state);
    assert_eq!(listed_windows(desk_shell(), &state), vec![1, 2, 3]);
    let start = centre_of(window_button(&state, 3));
    let over_one = centre_of(window_button(&state, 1));
    let (pressed, _) = pointer_down_at(state, start.x, start.y);
    let (dragged, _) = pointer_event(pressed, DesktopEvent::PointerMotion { position: over_one });
    assert_eq!(
        listed_windows(desk_shell(), &dragged),
        vec![1, 3, 2],
        "a window is carried to the first place among the windows, never among the pinned ones"
    );
    assert_eq!(
        pinned_programs(&dragged),
        vec![own_pin(TERMINAL_APPLICATION_ID)],
        "and it changes nothing about which programs are pinned"
    );
}

#[test]
fn a_button_of_a_program_that_is_not_running_is_drawn_darker_than_its_bar() {
    assert!(
        pinned_closed_rgba()
            .iter()
            .zip(bar_rgba())
            .take(3)
            .all(|(dark, bar)| *dark < bar),
        "the chip of a program that is not running sinks into the bar rather than standing out of it"
    );
    let mut state = without_window(&pinned_state(&[own_pin(TERMINAL_APPLICATION_ID)]), 1);
    let chip = pinned_button(&state, &own_pin(TERMINAL_APPLICATION_ID));
    refresh_scene(&mut state);
    assert!(
        !chip.contains(state.pointer),
        "the fixture must leave the pointer off the chip it reads"
    );
    assert!(
        state
            .scene
            .iter()
            .any(|element| element.rectangle == SceneRect::from_logical(chip)
                && element.rgba == pinned_closed_rgba()),
        "the chip itself must be drawn in the shade of a program that is not running"
    );
    for element in state.scene.iter().filter(|element| {
        element.rectangle != SceneRect::from_logical(chip) && element.rectangle.fits(chip)
    }) {
        assert!(
            element.rgba[..3]
                .iter()
                .all(|channel| *channel <= pinned_closed_text_rgba()[0]),
            "nothing drawn on such a chip may be brighter than the chip's own letters: {element:?}"
        );
    }
}

#[test]
fn a_dimmed_mark_keeps_its_coverage_and_loses_its_light() {
    let colour = [200, 120, 40, 255];
    assert_eq!(dimmed(colour, 100), colour, "full light changes nothing");
    let dark = dimmed(colour, PINNED_CLOSED_PERCENT);
    assert_eq!(
        dark[3], colour[3],
        "a picture drawn dark covers exactly what it covered"
    );
    for (dark, bright) in dark.iter().zip(colour).take(3) {
        assert!(*dark < bright, "every colour of it is drawn darker");
    }
    assert_eq!(dimmed([255, 255, 255, 255], 0), [0, 0, 0, 255]);
}

#[test]
fn every_bar_lists_the_same_windows_wherever_they_stand() {
    let mut state = desk_state();
    state.outputs.push(rect(1920, 0, 1920, 1080));
    rehome_displays(&mut state);
    state.windows[1].rectangle = rect(1960, 40, 400, 300);
    let state = migrate_state(state);
    let outputs = shell_outputs(&state);
    assert!(
        !rectangle_fits(state.windows[1].rectangle, work_area(outputs[0])),
        "the fixture must put one of the two windows on the other display"
    );
    assert_eq!(listed_windows(outputs[0], &state), vec![1, 2]);
    assert_eq!(
        listed_windows(outputs[1], &state),
        vec![1, 2],
        "the open programs are one desktop-wide list, not one list per display"
    );
}

#[test]
fn a_display_with_no_bar_still_lists_its_windows_on_the_bars_there_are() {
    let mut state = second_bar_hidden();
    state.windows[1].rectangle = rect(2000, 40, 400, 300);
    let state = migrate_state(state);
    let outputs = shell_outputs(&state);
    assert!(
        !outputs[1].bar && rectangle_fits(state.windows[1].rectangle, work_area(outputs[1])),
        "the fixture must stand one window on the display whose bar is hidden"
    );
    assert_eq!(
        listed_windows(outputs[0], &state),
        vec![1, 2],
        "a window on a display carrying no bar is still reachable from the bars that are left"
    );
    assert!(
        window_has_button(&state, 2),
        "and so it is a window the desktop may put away"
    );
}

#[test]
fn each_bar_scrolls_over_the_complete_shared_program_order() {
    let mut state = two_desk_state();
    state.outputs[1] = rect(1920, 0, 800, 600);
    rehome_displays(&mut state);
    state.windows = (1..=60)
        .map(|id| lone_window_at(id, TERMINAL_APPLICATION_ID))
        .collect();
    state.focused_window = Some(1);
    let state = migrate_state(state);
    let outputs = shell_outputs(&state);
    let strips = outputs
        .iter()
        .map(|output| window_strip(*output).expect("both displays carry a strip"))
        .collect::<Vec<_>>();
    assert!(
        strip_capacity(BarEdge::Bottom, strips[1]) < strip_capacity(BarEdge::Bottom, strips[0]),
        "the fixture must make the second display the narrower one"
    );
    assert_eq!(bar_entries(&state).len(), 60);
    assert_eq!(
        listed_windows(outputs[0], &state).len(),
        strip_capacity(BarEdge::Bottom, strips[0])
    );
    assert_eq!(
        listed_windows(outputs[1], &state).len(),
        strip_capacity(BarEdge::Bottom, strips[1])
    );
    assert!(listed_windows(outputs[0], &state).len() > listed_windows(outputs[1], &state).len());
    for (output, strip) in outputs.iter().zip(&strips) {
        for button in window_buttons(
            *output,
            &bar_entries(&state),
            open_bar_chip(&state, 0).as_ref(),
            false,
        ) {
            assert!(rectangle_fits(button.rectangle, *strip));
            assert_eq!(
                button.rectangle.width,
                window_button_mark_width(),
                "a shared list stands the same size on every bar that carries it"
            );
        }
    }
}

#[test]
fn a_crowded_strip_scrolls_after_using_every_mark_slot() {
    let mut state = desk_state();
    state.windows = (1..=60)
        .map(|id| lone_window_at(id, TERMINAL_APPLICATION_ID))
        .collect();
    state.focused_window = Some(1);
    let state = migrate_state(state);
    let strip = desk_strip();
    let buttons = window_buttons(
        desk_shell(),
        &bar_entries(&state),
        open_bar_chip(&state, 0).as_ref(),
        false,
    );
    assert!(
        buttons.len() < state.windows.len(),
        "60 windows must overflow a single strip"
    );
    assert_eq!(
        buttons
            .iter()
            .map(|button| button.entry.window())
            .collect::<Vec<_>>(),
        (1..=buttons.len() as u64).map(Some).collect::<Vec<_>>(),
        "the strip carries as many of the oldest windows as it can hold"
    );
    for button in &buttons {
        assert!(rectangle_fits(button.rectangle, strip));
        assert_eq!(
            button.rectangle.width,
            window_button_mark_width(),
            "a crowded strip packs marks rather than shrinking them"
        );
    }
    let one_more = i32::try_from(buttons.len() + 1).expect("button count fits i32");
    assert!(
        one_more * (window_button_mark_width() + window_button_gap()) - window_button_gap()
            > strip.width,
        "a hidden viewport entry must be one the strip truly cannot hold"
    );
    let last = buttons
        .last()
        .expect("a crowded strip lists chips")
        .entry
        .menu_target();
    let crowded = window_buttons(desk_shell(), &bar_entries(&state), Some(&last), false);
    let opened = crowded
        .last()
        .expect("the crowded strip still lists its last chip");
    assert!(
        opened.open && rectangle_fits(opened.rectangle, strip),
        "even the chip nearest the strip's end opens inside the strip: {:?}",
        opened.rectangle
    );
    assert!(
        crowded
            .iter()
            .all(|button| rectangle_fits(button.rectangle, strip)),
        "a strip with nothing spare pushes no chip off its own end"
    );
}

#[test]
fn a_window_button_carries_the_name_its_application_launch_uses() {
    for (application_id, label) in [
        (Some(TERMINAL_APPLICATION_ID), "Terminal"),
        (Some(MUTATOR_APPLICATION_ID), "Mutator"),
        // A declared application this generation does not identify, an
        // application it has never heard of, and a client the broker
        // adopted without an identity all read as a plain window.
        (Some(MERGE_MANAGER_APPLICATION_ID), UNNAMED_WINDOW_LABEL),
        (Some("future-panel"), UNNAMED_WINDOW_LABEL),
        (None, UNNAMED_WINDOW_LABEL),
    ] {
        let window = DesktopWindow {
            launch_context: 0,
            application_id: application_id.map(str::to_owned),
            ..window_at(1, TERMINAL_APPLICATION_ID)
        };
        assert_eq!(&*window_label(&window), label);
    }
}

#[test]
fn every_window_button_name_is_covered_by_the_body_font() {
    let mut labels = vec![UNNAMED_WINDOW_LABEL, LABEL_CUT_MARK];
    labels.extend(OWN_APPLICATIONS.iter().map(|application| application.label));
    for label in labels {
        assert!(
            label
                .chars()
                .all(|character| shell_font().lookup_glyph_index(character) != 0),
            "window button name {label:?} must be fully renderable by the glyph atlas"
        );
    }
}

#[test]
fn a_name_too_long_for_its_button_is_cut_and_marked() {
    let full = UNNAMED_WINDOW_LABEL;
    let width = text_width(body_font(), full);
    assert_eq!(fitted_text(body_font(), full, width), full);
    let cut = fitted_text(body_font(), full, width - 1);
    assert!(
        cut.ends_with(LABEL_CUT_MARK) && full.starts_with(&cut[..cut.len() - 2]),
        "a cut name keeps a prefix of the name and says that it was cut: {cut:?}"
    );
    assert!(text_width(body_font(), &cut) < width);
    assert_eq!(
        fitted_text(body_font(), full, 4),
        "",
        "a button too small to say anything says nothing at all"
    );
}

#[test]
fn the_shutdown_explanation_wraps_instead_of_losing_its_end() {
    let output = rect(0, 0, 1_280, 800);
    let layout = shutdown_confirmation_layout(output).expect("the standard output fits");
    let width = layout.panel.width - shutdown_panel_padding() * 2;
    let body_y = layout.panel.y + shutdown_panel_padding() + body_font().line_height + 14;
    let body_bottom = layout.cancel.y - shutdown_panel_padding();
    let line_step = body_font().line_height + 7;
    let remaining = usize::try_from(
        (body_bottom - body_y + line_step - body_font().line_height).max(0) / line_step,
    )
    .unwrap_or(0);
    let sentence = "Open applications will be asked to close and may ask you to save work.";
    let lines = wrapped_words(body_font(), sentence, width, remaining);
    assert!(
        lines.len() > 1,
        "the regression needs a sentence wider than one line"
    );
    assert_eq!(
        lines.join(" "),
        sentence,
        "room on the next line preserves the whole explanation"
    );
    assert!(
        lines
            .iter()
            .all(|line| text_width(body_font(), line) <= width),
        "every wrapped line stays inside the confirmation"
    );
}

#[test]
fn every_window_button_name_stays_inside_its_own_button() {
    let mut crowded = desk_state();
    // Enough windows to pack the strip, so the chips nearest its end are
    // the ones with barely any room to open into.
    crowded.windows = (1..=60)
        .map(|id| lone_window_at(id, MUTATOR_APPLICATION_ID))
        .collect();
    crowded.focused_window = Some(1);
    let crowded = migrate_state(crowded);
    let strip = desk_strip();
    let resting = window_buttons(
        desk_shell(),
        &bar_entries(&crowded),
        open_bar_chip(&crowded, 0).as_ref(),
        false,
    );
    let mut dropped_letters = false;
    for slot in [0, resting.len() / 2, resting.len() - 2, resting.len() - 1] {
        let mut state = crowded.clone();
        state.pointer = centre_of(resting[slot].rectangle);
        refresh_scene(&mut state);
        let buttons = window_buttons(
            desk_shell(),
            &bar_entries(&state),
            open_bar_chip(&state, 0).as_ref(),
            false,
        );
        let content = window_button_content(&buttons[slot]);
        dropped_letters |= content.label.as_str() != &*buttons[slot].entry.label;
        // The chip holding the keyboard wears its outline on its own edges,
        // which is the one thing the strip draws that stands neither on a
        // whole chip nor inside a chip's padded content box.
        let mut outline = Vec::new();
        for button in &buttons {
            if button.entry.window() == state.focused_window {
                push_border(
                    &mut outline,
                    button.rectangle,
                    window_button_focus_edge_rgba(),
                );
            }
        }
        let mut scrollbar = Vec::new();
        push_shell_scrollbar(
            &mut scrollbar,
            OutputGrid::of(&state, 0),
            displayed_bar_projection(&state, 0).unwrap().scrollbar,
            false,
        );
        for element in state
            .scene
            .iter()
            .filter(|element| element.rectangle.fits(strip))
        {
            assert!(
                outline.contains(element)
                    || scrollbar.contains(element)
                    || buttons.iter().any(|button| {
                        element.rectangle == SceneRect::from_logical(button.rectangle)
                            || element.rectangle.fits(Rect {
                                x: button.rectangle.x + window_button_padding(),
                                width: button.rectangle.width - window_button_padding() * 2,
                                ..button.rectangle
                            })
                    }),
                "strip element {:?} is neither a button, nor the focused chip's \
                 outline, nor inside a button's padded content box",
                element.rectangle
            );
        }
    }
    assert!(
        dropped_letters,
        "a chip with no room left to open into must be the one that keeps \
         the mark and cuts the name"
    );
}

fn drawn_mark(grid: OutputGrid, button: &WindowButton, rgba: [u8; 4]) -> Vec<SolidSceneElement> {
    let content = window_button_content(button);
    let mut drawn = Vec::new();
    push_window_mark(
        &mut drawn,
        grid,
        content.icon,
        &button.entry.mark,
        rgba,
        100,
    );
    assert!(
        !drawn.is_empty(),
        "the {:?} mark must draw something at all",
        button.entry.mark
    );
    drawn
}

/// How much of one logical pixel of a mark is covered, `(dx, dy)` from the
/// mark's own center, read back out of the runs it rasterizes to.
fn mark_coverage(icon: WindowIcon, scale_percent: u32, dx: f32, dy: f32) -> u8 {
    let scale = scale_percent as f32 / 100.0;
    // Silhouettes use logical offsets from center (rounded after scaling); runs repeat vertically,
    // so match straddling runs rather than only run starts.
    let (x, y) = ((dx * scale).round() as i32, (dy * scale).round() as i32);
    window_icon_runs(icon, scale_percent)
        .iter()
        .find(|run| {
            (run.y..run.y + run.height).contains(&y) && (run.x..run.x + run.width).contains(&x)
        })
        .map_or(0, |run| run.sample)
}

#[test]
fn every_program_the_launcher_offers_is_drawn_with_a_mark_of_its_own() {
    let mut marks = Vec::new();
    for (entry, _) in own_menu_applications() {
        let icon = window_mark(&window_at(1, entry.application_id));
        assert_ne!(
            icon,
            WindowMark::Art(WindowIcon::Plain),
            "the launcher's {:?} entry must be drawn with a mark of its own",
            entry.label
        );
        assert!(
            !marks.contains(&icon),
            "the launcher's {:?} entry must not reuse the {icon:?} mark",
            entry.label
        );
        marks.push(icon);
    }
    // A declared application the menu does not launch, an application this
    // generation has never heard of, and a client the broker adopted
    // without an identity all fall back to the plain mark.
    for application_id in [
        Some(MERGE_MANAGER_APPLICATION_ID),
        Some("future-panel"),
        None,
    ] {
        let window = DesktopWindow {
            launch_context: 0,
            application_id: application_id.map(str::to_owned),
            ..window_at(1, TERMINAL_APPLICATION_ID)
        };
        assert_eq!(
            window_mark(&window),
            WindowMark::Art(WindowIcon::Plain),
            "a program with no mark of its own must still be drawn as one"
        );
    }
}

#[test]
fn a_window_button_wears_the_mark_of_the_program_it_stands_for() {
    let mut state = desk_state();
    state.windows = vec![
        window_at(1, TERMINAL_APPLICATION_ID),
        window_at(2, MUTATOR_APPLICATION_ID),
        window_at(3, "future-panel"),
    ];
    state.focused_window = Some(1);
    refresh_scene(&mut state);
    let buttons = window_buttons(
        desk_shell(),
        &bar_entries(&state),
        open_bar_chip(&state, 0).as_ref(),
        false,
    );
    assert_eq!(
        buttons
            .iter()
            .map(|button| button.entry.mark.clone())
            .collect::<Vec<_>>(),
        vec![
            WindowMark::Art(WindowIcon::Terminal),
            WindowMark::Art(WindowIcon::Mutator),
            WindowMark::Art(WindowIcon::Plain)
        ],
        "every chip carries the mark of the program it stands for, and the \
         one whose program has none carries the fallback"
    );
    let grid = OutputGrid::of(&state, 0);
    for button in &buttons {
        for element in drawn_mark(grid, button, text_rgba()) {
            assert!(
                state.scene.contains(&element),
                "the bar is missing {:?} of the {:?} mark",
                element.rectangle,
                button.entry.mark
            );
        }
    }
}

/// An identity no system installs anything under, so what the shell makes
/// of it is decided by this generation's rules and not by whatever happens
/// to be on the machine running the test.
const UNINSTALLED_IDENTITY: &str = "com.example.NotAProgram7f3a";
const UNINSTALLED_IDENTITY_NAME: &str = "NotAProgram7f3a";

/// Broker launch identity (process tree) tracks what launched the window (e.g. terminal ->
/// browser), while the bar must name and draw the window's own client program.
#[test]
fn a_window_is_named_and_drawn_by_its_own_program_and_not_by_the_one_that_launched_it() {
    let launched_by_the_terminal = DesktopWindow {
        launch_context: 0,
        client_app_id: UNINSTALLED_IDENTITY.to_owned(),
        ..window_at(1, TERMINAL_APPLICATION_ID)
    };
    assert_eq!(
        &*window_label(&launched_by_the_terminal),
        UNINSTALLED_IDENTITY_NAME,
        "a window is called after the program it belongs to"
    );
    assert_ne!(
        window_mark(&launched_by_the_terminal),
        WindowMark::Art(WindowIcon::Terminal),
        "a window that is not a terminal must not wear the terminal's mark"
    );
    // And the launch identity is still what the broker said it was: this
    // generation reads it for what a window may do, never for what it is.
    assert_eq!(
        launched_by_the_terminal.application_id.as_deref(),
        Some(TERMINAL_APPLICATION_ID)
    );
}

#[test]
fn a_window_that_says_nothing_about_itself_is_named_by_its_launch() {
    let silent = window_at(1, TERMINAL_APPLICATION_ID);
    assert!(
        silent.client_app_id.is_empty(),
        "the fixture must say nothing"
    );
    assert_eq!(&*window_label(&silent), "Terminal");
    assert_eq!(window_mark(&silent), WindowMark::Art(WindowIcon::Terminal));
    let blank = DesktopWindow {
        launch_context: 0,
        client_app_id: "   ".to_owned(),
        ..silent
    };
    assert_eq!(&*window_label(&blank), "Terminal");
    assert_eq!(window_mark(&blank), WindowMark::Art(WindowIcon::Terminal));
}

/// When neither client identity nor launch resolves a known program, the window shares its chip
/// with nothing else, so naming it by its own title cannot mislabel other windows.
#[test]
fn a_window_no_program_is_known_for_is_named_by_its_own_title() {
    let mut unknown = DesktopWindow {
        launch_context: 0,
        application_id: Some("future-panel".to_owned()),
        title: "Field Notes - untitled".to_owned(),
        ..window_at(1, TERMINAL_APPLICATION_ID)
    };
    assert_eq!(
        window_program(&unknown),
        None,
        "the fixture must belong to no program at all"
    );
    assert_eq!(&*window_label(&unknown), "Field Notes - untitled");
    // A window the broker adopted without any launch identity either is in
    // exactly the same position, and is answered the same way.
    unknown.application_id = None;
    assert_eq!(window_program(&unknown), None);
    assert_eq!(&*window_label(&unknown), "Field Notes - untitled");
    // A title is the client's own string, so it is taken as the switcher
    // takes it: trimmed, and no name at all when nothing is left of it.
    unknown.title = "  Reader  ".to_owned();
    assert_eq!(&*window_label(&unknown), "Reader");
    unknown.title = "   ".to_owned();
    assert_eq!(&*window_label(&unknown), UNNAMED_WINDOW_LABEL);
    unknown.title = String::new();
    assert_eq!(&*window_label(&unknown), UNNAMED_WINDOW_LABEL);
}

/// A chip represents all windows of a known program, so it keeps the program name rather than
/// renaming itself as the user switches between differently titled windows.
#[test]
fn a_window_of_a_known_program_is_named_by_the_program_and_not_by_its_title() {
    let launched = DesktopWindow {
        launch_context: 0,
        title: "seeddesk@seed: ~/projects".to_owned(),
        ..window_at(1, TERMINAL_APPLICATION_ID)
    };
    assert_eq!(&*window_label(&launched), "Terminal");
    let declared = DesktopWindow {
        launch_context: 0,
        client_app_id: MUTATOR_CLIENT_APP_ID.to_owned(),
        title: "Mutator — chat 7".to_owned(),
        ..launched
    };
    assert_eq!(&*window_label(&declared), "Mutator");
}

/// Compatibility-layer games and Java apps often declare gibberish window-system IDs, so
/// unknown-program windows prefer their window title and only fall back to the formatted ID when
/// untitled.
#[test]
fn a_window_of_a_program_nothing_names_is_named_by_its_own_title() {
    let mut declared = DesktopWindow {
        launch_context: 0,
        client_app_id: UNINSTALLED_IDENTITY.to_owned(),
        title: "  Mirror Lake - Build 12  ".to_owned(),
        ..window_at(1, TERMINAL_APPLICATION_ID)
    };
    let program = declared_program(UNINSTALLED_IDENTITY).expect("an identity is a program");
    assert!(
        !program.named,
        "the fixture's identity must be one nothing on this machine names"
    );
    assert_eq!(
        window_program(&declared),
        Some(PinnedProgram::Declared(UNINSTALLED_IDENTITY.to_owned())),
        "the window still belongs to its program; only its name changed"
    );
    assert_eq!(
        &*window_label(&declared),
        "Mirror Lake - Build 12",
        "the title is trimmed and taken whole, and the launch that opened \
         the window names nothing about it"
    );
    declared.title = "   ".to_owned();
    assert_eq!(&*window_label(&declared), UNINSTALLED_IDENTITY_NAME);
    declared.title = String::new();
    assert_eq!(&*window_label(&declared), UNINSTALLED_IDENTITY_NAME);
}

/// Two windows of a program nothing names share one place, named after the
/// title of the first of them — the window the place reads its mark off too
/// — so walking between them leaves the chip's name where it was.
#[test]
fn a_place_of_a_program_nothing_names_keeps_its_first_windows_title() {
    let mut state = desk_state();
    state.windows = vec![
        DesktopWindow {
            client_app_id: UNINSTALLED_IDENTITY.to_owned(),
            title: "Mirror Lake".to_owned(),
            ..window_at(1, TERMINAL_APPLICATION_ID)
        },
        DesktopWindow {
            client_app_id: UNINSTALLED_IDENTITY.to_owned(),
            title: "Mirror Lake Settings".to_owned(),
            ..window_at(2, TERMINAL_APPLICATION_ID)
        },
    ];
    state.focused_window = Some(1);
    let state = migrate_state(state);
    assert_eq!(
        listed_places(desk_shell(), &state),
        vec![vec![1, 2]],
        "both windows stand in their program's one place"
    );
    let labels = |state: &DesktopState| {
        bar_entries(state)
            .iter()
            .map(|entry| entry.label.to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(labels(&state), ["Mirror Lake"]);
    let (walked, _) = press_place(state, 1);
    assert_eq!(
        walked.focused_window,
        Some(2),
        "the fixture must have walked to the second window"
    );
    assert_eq!(
        labels(&walked),
        ["Mirror Lake"],
        "the chip does not rename itself as the person walks its windows"
    );
}

/// SeedDesk's own programs are the ones no desktop entry describes, so
/// this generation answers for them — by the identity their windows carry,
/// which is what survives being opened from somewhere other than the menu.
#[test]
fn seeddesks_own_program_is_known_by_the_identity_its_windows_declare() {
    let opened_from_anywhere = DesktopWindow {
        launch_context: 0,
        client_app_id: MUTATOR_CLIENT_APP_ID.to_owned(),
        application_id: None,
        ..window_at(1, TERMINAL_APPLICATION_ID)
    };
    assert_eq!(&*window_label(&opened_from_anywhere), "Mutator");
    assert_eq!(
        window_mark(&opened_from_anywhere),
        WindowMark::Art(WindowIcon::Mutator)
    );
}

/// A program named by an identity the system holds no picture for still
/// gets a mark: the chip is what can be pressed, and a chip with nothing
/// drawn in it says a window is missing rather than that one is there.
#[test]
fn a_program_with_no_picture_on_this_system_still_wears_a_mark() {
    let grid = scaled_grid(MIN_DISPLAY_SCALE_PERCENT);
    let box_rectangle = rect(4, 4, window_icon_width(), window_icon_height());
    let mut missing = Vec::new();
    push_window_mark(
        &mut missing,
        grid,
        box_rectangle,
        &WindowMark::Picture(Rc::from("seeddesk-no-such-picture-7f3a")),
        text_rgba(),
        100,
    );
    let mut plain = Vec::new();
    push_window_mark(
        &mut plain,
        grid,
        box_rectangle,
        &WindowMark::Art(WindowIcon::Plain),
        text_rgba(),
        100,
    );
    assert!(!plain.is_empty(), "the plain mark must draw something");
    assert_eq!(
        missing, plain,
        "a picture this system does not hold falls back to the plain mark"
    );
}

/// Tests icon bitmap rendering across all display scales (fitted in device pixels): preserves
/// colors, emits nothing for transparent margins, and clips within the mark box.
#[test]
fn a_programs_picture_is_drawn_in_its_own_colours_inside_its_own_box() {
    let box_rectangle = rect(6, 3, switcher_icon_width(), switcher_icon_height());
    for scale_percent in scale_steps() {
        let grid = scaled_grid(scale_percent);
        let size = mark_device_size(grid, box_rectangle);
        assert!(size > 0, "a mark box has room at scale {scale_percent}");
        // Two flat halves and a transparent margin: the halves say the
        // colours survived, and the margin says a picture is not a
        // rectangle of its own background.
        let mut pixels = vec![[0u8; 4]; (size * size) as usize];
        for row in 1..size - 1 {
            for column in 1..size - 1 {
                let index = (row * size + column) as usize;
                pixels[index] = if column < size / 2 {
                    [200, 30, 40, 255]
                } else {
                    [20, 90, 220, 255]
                };
            }
        }
        let picture = ProgramPicture {
            runs: picture_runs(&icon::Bitmap {
                width: size,
                height: size,
                pixels,
            }),
            size,
            image: OnceCell::new(),
        };
        let mut drawn = Vec::new();
        push_device_picture(&mut drawn, grid, box_rectangle, &picture, 100);
        assert!(
            !drawn.is_empty(),
            "the picture must draw something at scale {scale_percent}"
        );
        for element in &drawn {
            assert!(
                element.rectangle.fits(box_rectangle),
                "the picture leaves its box at scale {scale_percent}: {:?}",
                element.rectangle
            );
            assert!(
                !element.pointer_opaque,
                "a mark is decoration inside whatever claimed the press"
            );
        }
        for colour in [[200, 30, 40, 255], [20, 90, 220, 255]] {
            assert!(
                drawn.iter().any(|element| element.rgba == colour),
                "the picture's own {colour:?} never reached the scene at scale \
                 {scale_percent}"
            );
        }
    }
}

/// Image and run-rectangle rendering must match pixel-for-pixel because the detail ladder falls
/// back to runs when images exceed budget, which would otherwise change the icon mid-use.
#[test]
fn a_program_s_picture_is_the_same_drawing_as_an_image_and_as_runs() {
    let edge = 12;
    let picture =
        fitted_picture(&costliest_picture(edge), edge).expect("a small picture is affordable");
    let image = picture.image().expect("a bounded picture has an image");
    assert_eq!((image.width, image.height), (picture.size, picture.size));
    let mut drawn = vec![false; (picture.size * picture.size) as usize];
    for (rectangle, colour) in &picture.runs {
        for row in rectangle.y..rectangle.bottom() {
            for column in rectangle.x..rectangle.right() {
                let index = row as usize * picture.size as usize + column as usize;
                assert!(!drawn[index], "two runs claim the same pixel");
                drawn[index] = true;
                assert_eq!(
                    &image.pixels[index * 4..index * 4 + 4],
                    colour,
                    "the image disagrees with the rectangle drawn at \
                     ({column}, {row})"
                );
            }
        }
    }
    for (index, painted) in drawn.iter().copied().enumerate() {
        assert!(
            painted || image.pixels[index * 4..index * 4 + 4] == [0; 4],
            "the image paints a pixel no rectangle draws"
        );
    }
}

/// A picture whose every neighbouring pixel differs, so nothing merges and
/// its whole square is one rectangle per pixel: the most a picture of that
/// size can ever cost.
fn costliest_picture(edge: u32) -> icon::Bitmap {
    let mut pixels = Vec::with_capacity((edge * edge) as usize);
    for row in 0..edge {
        for column in 0..edge {
            pixels.push(if (row + column) % 2 == 0 {
                [230, 40, 60, 255]
            } else {
                [30, 200, 90, 255]
            });
        }
    }
    icon::Bitmap {
        width: edge,
        height: edge,
        pixels,
    }
}

/// Costly icons are paid once per chip per screen; over-budget pictures downscale inside the box
/// instead of disappearing, falling back to a built-in mark only if still unaffordable.
#[test]
fn a_picture_too_costly_to_draw_whole_stands_smaller_rather_than_vanishing() {
    let plain = fitted_picture(&costliest_picture(4), 4).expect("a small picture is affordable");
    assert_eq!(
        plain.size, 4,
        "an affordable picture fills the square asked for"
    );
    assert_eq!(plain.runs.len(), 16);

    // Costly at the size asked for, affordable once the same picture is
    // averaged down into the smaller square.
    let asked = 40;
    assert!(
        (asked * asked) as usize > MAX_PICTURE_ELEMENTS
            && ((asked * 2 / 3) * (asked * 2 / 3)) as usize <= MAX_PICTURE_ELEMENTS
    );
    let reduced = fitted_picture(&costliest_picture(asked), asked)
        .expect("a costly picture is still drawn, smaller");
    assert!(reduced.size < asked, "{} is not smaller", reduced.size);
    assert!(reduced.runs.len() <= MAX_PICTURE_ELEMENTS);

    // Costly at every size this tries, because the picture is already
    // smaller than both squares and is therefore never averaged at all.
    assert!(
        fitted_picture(&costliest_picture(42), 64).is_none(),
        "a picture that cannot be afforded at any size gives way to a mark"
    );
    assert!(
        fitted_picture(&costliest_picture(4), 0).is_none(),
        "a box with no room holds no picture"
    );
}

/// Quantizes font and icon coverage onto the shell's discrete sampling levels so neighboring
/// anti-aliased pixels merge into single scene rectangles instead of costing one element per pixel.
#[test]
fn every_anti_aliased_edge_stands_on_the_shells_own_coverage_levels() {
    let sampled = (0..=COVERAGE_SAMPLES * COVERAGE_SAMPLES)
        .map(|hits| {
            u8::try_from(
                u32::try_from(hits).expect("a sample count is not negative") * 255
                    / (COVERAGE_SAMPLES * COVERAGE_SAMPLES) as u32,
            )
            .expect("a coverage level is a fraction of 255")
        })
        .collect::<Vec<_>>();
    assert_eq!(
        sampled.len(),
        COVERAGE_LEVELS as usize,
        "the levels are counted from the samples that produce them"
    );
    for raw in 0..=u8::MAX {
        let rounded = quantized_coverage(raw);
        assert!(
            sampled.contains(&rounded),
            "coverage {raw} rounded onto {rounded}, which is no level the \
             shell's own art can draw"
        );
        let step = 255 / (COVERAGE_LEVELS as i32 - 1);
        assert!(
            (i32::from(rounded) - i32::from(raw)).abs() <= step,
            "coverage {raw} moved to {rounded}, further than one level"
        );
    }
    // Nothing becomes invisible and nothing stops being solid, so rounding
    // can neither push an element the broker refuses nor turn a glyph's
    // filled interior translucent.
    assert_eq!(quantized_coverage(0), 0);
    assert_eq!(quantized_coverage(u8::MAX), u8::MAX);
    // The face the shell draws with is rasterized in far more levels than
    // these, which is the case the rounding exists for.
    let glyph = shell_glyph(body_font().face, body_font().size * 2.0, 'e');
    assert!(
        glyph
            .coverage
            .iter()
            .any(|sample| *sample > 0 && *sample < 255),
        "a curved glyph has an anti-aliased edge to round"
    );
    for sample in &glyph.coverage {
        assert!(
            sampled.contains(sample),
            "a rasterized glyph kept coverage {sample}, which is no level \
             the shell's own art can draw"
        );
    }
}

/// A picture's edge is merged on what the shell draws rather than on what
/// the picture holds, so two pixels the shell paints the same colour are
/// one rectangle however finely the picture distinguished them.
#[test]
fn a_pictures_edge_merges_on_the_colour_it_is_drawn_in() {
    let edge = |alpha: u8| [40u8, 90, 160, alpha];
    // Four alphas a hair apart, which one anti-aliased border really looks
    // like and which the shell draws in one colour.
    let picture = icon::Bitmap {
        width: 4,
        height: 1,
        pixels: vec![edge(201), edge(203), edge(205), edge(207)],
    };
    let runs = picture_runs(&picture);
    assert_eq!(
        runs.len(),
        1,
        "one border is one rectangle, not {}",
        runs.len()
    );
    assert_eq!(runs[0].0.width, 4);
    // An alpha the levels really do tell apart still parts the run, so the
    // merging is the levels' and not a border swallowing its own shape.
    let parted = icon::Bitmap {
        width: 2,
        height: 1,
        pixels: vec![edge(64), edge(192)],
    };
    assert_eq!(picture_runs(&parted).len(), 2);
    // And an alpha too faint for the lowest level draws nothing, which is
    // what keeps an invisible element out of the scene.
    let faintest = icon::Bitmap {
        width: 1,
        height: 1,
        pixels: vec![edge(1)],
    };
    assert!(picture_runs(&faintest).is_empty());
    // An empty picture falls back to the built-in mark instead of drawing a blank square;
    // sub-threshold alpha (e.g. 1) paints nothing after quantization and must trigger the same
    // fallback as alpha 0.
    let square = |pixel: [u8; 4]| icon::Bitmap {
        width: 8,
        height: 8,
        pixels: vec![pixel; 64],
    };
    assert!(fitted_picture(&square([0; 4]), 8).is_none());
    assert!(fitted_picture(&square(edge(1)), 8).is_none());
}

/// The run merging every picture is drawn through: one rectangle per run of
/// one colour, grown downward while the rows repeat, and nothing at all for
/// a transparent pixel.
#[test]
fn a_picture_is_drawn_as_merged_runs_and_never_as_single_pixels() {
    let opaque = [17u8, 34, 51, 255];
    let picture = icon::Bitmap {
        width: 4,
        height: 3,
        pixels: vec![opaque; 12],
    };
    assert_eq!(
        picture_runs(&picture),
        vec![(rect(0, 0, 4, 3), opaque)],
        "one flat picture is one rectangle"
    );
    let blank = icon::Bitmap {
        width: 4,
        height: 3,
        pixels: vec![[0; 4]; 12],
    };
    assert!(
        picture_runs(&blank).is_empty(),
        "a transparent picture draws nothing at all"
    );
}

#[test]
fn a_chip_of_any_width_holds_its_mark_and_whatever_name_is_left() {
    let grid = scaled_grid(MIN_DISPLAY_SCALE_PERCENT);
    let mut dropped_a_name = false;
    for width in window_button_mark_width()..=window_button_width() {
        let button = WindowButton {
            available: true,
            edge: BarEdge::Bottom,
            entry: BarEntry {
                slot: BarTarget::Window(1),
                windows: vec![1],
                active: Some(1),
                label: Rc::from(UNNAMED_WINDOW_LABEL),
                mark: WindowMark::Art(WindowIcon::Plain),
            },
            rectangle: rect(0, 0, width, bar_height() - window_button_margin() * 2),
            open: width > window_button_mark_width(),
        };
        let padded = Rect {
            x: button.rectangle.x + window_button_padding(),
            width: width - window_button_padding() * 2,
            ..button.rectangle
        };
        let content = window_button_content(&button);
        dropped_a_name |= content.label.is_empty();
        assert!(
            rectangle_fits(content.icon, padded),
            "a chip {width} wide must hold the box its mark is drawn from"
        );
        if !content.label.is_empty() {
            assert!(
                content.label_x + text_width(body_font(), &content.label) <= padded.right(),
                "a chip {width} wide must hold what is left of its name beside that box"
            );
        }
        for element in drawn_mark(grid, &button, text_rgba()) {
            assert!(
                element.rectangle.fits(padded),
                "a chip {width} wide draws {:?} outside its own padding",
                element.rectangle
            );
        }
    }
    assert!(
        dropped_a_name,
        "the narrowest chips must be the ones that keep the mark and drop the name"
    );
}

#[test]
fn a_program_mark_stays_inside_its_chip_at_every_render_scale() {
    {
        assert!(
            window_button_mark_width() <= window_button_width()
                && window_icon_height() <= bar_height() - window_button_margin() * 2,
            "the mark's box must fit the resting chip that is drawn from it alone"
        );
    }
    let mut state = desk_state();
    state.windows = (1..=24)
        .map(|id| lone_window_at(id, MUTATOR_APPLICATION_ID))
        .collect();
    state.focused_window = Some(1);
    let state = migrate_state(state);
    let buttons = window_buttons(
        desk_shell(),
        &bar_entries(&state),
        open_bar_chip(&state, 0).as_ref(),
        false,
    );
    assert!(!buttons.is_empty(), "the fixture must lay out chips");
    for scale_percent in scale_steps() {
        let grid = scaled_grid(scale_percent);
        for button in &buttons {
            for element in drawn_mark(grid, button, text_rgba()) {
                assert!(
                    element.rectangle.fits(button.rectangle),
                    "the {:?} mark leaves its chip at scale {scale_percent}: {:?}",
                    button.entry.mark,
                    element.rectangle
                );
            }
        }
    }
}

#[test]
fn the_program_marks_read_as_the_programs_they_stand_for() {
    for scale_percent in scale_steps() {
        let ink = |icon, dx, dy| mark_coverage(icon, scale_percent, dx, dy);
        // Sample offsets are derived from the mark geometry constants (logical pixels from center)
        // so resizing a mark keeps checks aligned with its edges, interior, and title band.
        let edge_x = WINDOW_ICON_SCREEN_HALF_WIDTH - 0.5;
        let edge_y = WINDOW_ICON_SCREEN_HALF_HEIGHT - 0.5;
        let inside_x = WINDOW_ICON_SCREEN_HALF_WIDTH / 2.0;
        let band_y = PLAIN_ICON_TITLE_BOTTOM - WINDOW_ICON_FRAME / 2.0;
        // Both window-shaped marks stand in one screen outline, which is
        // what makes the fallback read as a program rather than as a blank.
        for icon in [WindowIcon::Terminal, WindowIcon::Plain] {
            assert!(
                ink(icon, -edge_x, 0.0) > 0 && ink(icon, edge_x, 0.0) > 0,
                "the {icon:?} outline must reach both sides at scale {scale_percent}"
            );
            assert!(
                ink(icon, 0.0, -edge_y) > 0 && ink(icon, 0.0, edge_y) > 0,
                "and its top and its bottom at scale {scale_percent}"
            );
            assert_eq!(
                ink(icon, inside_x, 0.0),
                0,
                "around a screen that stays empty at scale {scale_percent}"
            );
        }
        assert!(
            ink(WindowIcon::Plain, 0.0, band_y) > 0,
            "the plain mark must fill its title band at scale {scale_percent}"
        );
        assert_eq!(
            ink(WindowIcon::Plain, -3.0, 0.0),
            0,
            "and hold nothing under it at scale {scale_percent}"
        );
        assert_eq!(
            ink(WindowIcon::Terminal, 0.0, band_y),
            0,
            "the terminal's mark must carry no title band at scale {scale_percent}"
        );
        assert!(
            ink(WindowIcon::Terminal, -3.0, 0.0) > 0,
            "its prompt's chevron must stand left of center at scale {scale_percent}"
        );
        assert!(
            ink(WindowIcon::Terminal, 3.0, 4.5) > 0,
            "and its cursor on the line below at scale {scale_percent}"
        );
        // Checks Mutator's double-helix mark using geometry-derived offsets (rails crossing at
        // center, paired upper rung, and split lower rung) so probes follow any size changes.
        let open_row = MUTATOR_ICON_PAIRED_RUNG / 2.0;
        let (upper_half, lower_half) = (
            MUTATOR_ICON_SLIPPED_RUNG[0].0,
            MUTATOR_ICON_SLIPPED_RUNG[1].0,
        );
        let past_rails = MUTATOR_ICON_RAIL + MUTATOR_ICON_LINE + 1.0;
        assert!(
            ink(WindowIcon::Mutator, -MUTATOR_ICON_RAIL, -MUTATOR_ICON_END) > 0
                && ink(WindowIcon::Mutator, MUTATOR_ICON_RAIL, MUTATOR_ICON_END) > 0,
            "the Mutator's rails must reach top and bottom at scale {scale_percent}"
        );
        assert!(
            ink(WindowIcon::Mutator, 0.0, 0.0) > 0,
            "its strands must cross at the mark's center at scale {scale_percent}"
        );
        assert!(
            ink(WindowIcon::Mutator, 0.0, MUTATOR_ICON_PAIRED_RUNG) > 0,
            "a whole rung must pair them at scale {scale_percent}"
        );
        assert_eq!(
            ink(WindowIcon::Mutator, 0.0, open_row),
            0,
            "and the pair must stand open between the two at scale {scale_percent}"
        );
        // The rung below the crossing is the mutation the mark is named
        // for: its halves lie a line apart and never meet in the middle.
        assert!(
            ink(WindowIcon::Mutator, -MUTATOR_ICON_RAIL / 2.0, upper_half) > 0
                && ink(WindowIcon::Mutator, MUTATOR_ICON_RAIL / 2.0, lower_half) > 0,
            "the slipped rung must run along two rows at scale {scale_percent}"
        );
        assert_eq!(
            ink(WindowIcon::Mutator, -MUTATOR_ICON_RAIL / 2.0, lower_half),
            0,
            "with neither half on the other's row at scale {scale_percent}"
        );
        assert!(
            ink(WindowIcon::Mutator, 0.0, upper_half) == 0
                && ink(WindowIcon::Mutator, 0.0, lower_half) == 0,
            "and nothing joining them across the middle at scale {scale_percent}"
        );
        assert_eq!(
            ink(WindowIcon::Mutator, past_rails, 0.0),
            0,
            "nothing of the helix may stand outside its rails at scale {scale_percent}"
        );
    }
}

#[test]
fn the_textless_fallback_drops_the_program_marks_with_the_names() {
    let state = desk_state();
    let grid = OutputGrid::of(&state, 0);
    let buttons = window_buttons(
        desk_shell(),
        &bar_entries(&state),
        open_bar_chip(&state, 0).as_ref(),
        false,
    );
    let button = buttons.first().expect("the desk fixture lists windows");
    let mark = drawn_mark(grid, button, text_rgba());
    for (detail, drawn) in [
        (SceneDetail::FULL, true),
        (SceneDetail::CONTROLS, true),
        (SceneDetail::MARK, false),
        (SceneDetail::SOLIDS, false),
    ] {
        let scene = compose_scene(&state, None, detail);
        let present = mark
            .iter()
            .filter(|element| scene.elements.contains(element))
            .count();
        assert_eq!(
            present,
            if drawn { mark.len() } else { 0 },
            "{detail:?} must {} a chip's mark exactly as it does its name",
            if drawn { "draw" } else { "drop" }
        );
    }
}

#[test]
fn the_window_strip_shows_which_window_is_focused_and_which_is_under_the_pointer() {
    let before = desk_state();
    let focused = window_button(&before, 1);
    let resting = window_button(&before, 2);
    assert!(
        before.scene.iter().any(|element| {
            element.rectangle == SceneRect::from_logical(focused)
                && element.rgba == button_armed_rgba()
                && !element.pointer_opaque
        }),
        "the focused window's button is armed, and leaves the pointer claim to the bar under it"
    );
    assert!(
        before.scene.iter().any(
            |element| element.rectangle == SceneRect::from_logical(resting)
                && element.rgba == panel_control_rgba()
        ),
        "every other window's button rests"
    );
    let hovered = drag_event(
        before.clone(),
        DesktopEvent::PointerMotion {
            position: centre_of(resting),
        },
    );
    let opened = window_button(&hovered, 2);
    assert!(
        opened.x == resting.x && opened.width > resting.width,
        "the chip under the pointer opens where it already stood: {opened:?}"
    );
    assert!(
        hovered.scene.iter().any(|element| {
            element.rectangle == SceneRect::from_logical(opened)
                && element.rgba == panel_control_hover_rgba()
        }),
        "the button under the pointer lights up"
    );
    assert_eq!(
        window_button(&hovered, 1),
        focused,
        "and the chip beside it stays exactly where it was"
    );
    validate_migration(&before, &hovered)
        .expect("the window strip must pass broker migration validation");
}

#[test]
fn only_the_focused_chip_wears_the_lighter_green_outline() {
    let state = desk_state();
    assert_eq!(state.focused_window, Some(1));
    let focused = window_button(&state, 1);
    let mut outline = Vec::new();
    push_border(&mut outline, focused, window_button_focus_edge_rgba());
    for edge in &outline {
        assert!(
            state.scene.contains(edge),
            "the focused chip must wear the edge {edge:?}"
        );
    }
    assert_eq!(
        state
            .scene
            .iter()
            .filter(|element| element.rgba == window_button_focus_edge_rgba())
            .count(),
        outline.len(),
        "and nothing else on the strip wears that green"
    );
    // The outline is one of the solid shapes a chip is made of, not a label
    // on it, so it survives every step of the detail ladder the fill does.
    for detail in [
        SceneDetail::FULL,
        SceneDetail::CONTROLS,
        SceneDetail::ENTRIES,
        SceneDetail::MARK,
        SceneDetail::SOLIDS,
    ] {
        let scene = compose_scene(&state, None, detail);
        assert!(
            outline.iter().all(|edge| scene.elements.contains(edge)),
            "{detail:?} must keep the focus outline it keeps the chip itself at"
        );
    }
    let moved = release_alt(tab(state, alt()));
    assert_eq!(moved.focused_window, Some(2));
    assert!(
        !moved
            .scene
            .iter()
            .any(|element| element.rectangle == outline[0].rectangle
                && element.rgba == window_button_focus_edge_rgba()),
        "the chip that lost the keyboard must lose its outline with it"
    );
    let mut followed = Vec::new();
    push_border(
        &mut followed,
        window_button(&moved, 2),
        window_button_focus_edge_rgba(),
    );
    for edge in &followed {
        assert!(
            moved.scene.contains(edge),
            "and the chip that took it must wear the edge {edge:?}"
        );
    }
}
