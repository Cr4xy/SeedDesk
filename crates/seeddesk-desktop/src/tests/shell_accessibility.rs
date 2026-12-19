#[derive(Clone, Debug, PartialEq)]
struct Heard {
    depth: usize,
    path: String,
    role: String,
    name: String,
    enabled: bool,
    editable: bool,
    defunct: bool,
    focused: bool,
    selected: bool,
}

fn reader_call(
    bridge: &mut seeddesk_ui::accessibility::Bridge,
    path: &str,
    interface: &str,
    member: &str,
    body: Vec<seeddesk_ui::accessibility::Value>,
) -> seeddesk_ui::accessibility::Reply {
    let mut call = seeddesk_ui::accessibility::Message::call(":1.5", path, interface, member, body);
    call.serial = 1;
    call.sender = Some(":1.9".to_owned());
    bridge.handle(&call)
}

fn reader_answer(
    bridge: &mut seeddesk_ui::accessibility::Bridge,
    path: &str,
    interface: &str,
    member: &str,
    body: Vec<seeddesk_ui::accessibility::Value>,
) -> seeddesk_ui::accessibility::Message {
    match reader_call(bridge, path, interface, member, body) {
        seeddesk_ui::accessibility::Reply::Message(message) => message,
        seeddesk_ui::accessibility::Reply::Action(..)
        | seeddesk_ui::accessibility::Reply::TextAction(..) => {
            panic!("a query is answered, never dispatched")
        }
        seeddesk_ui::accessibility::Reply::Query(..) => {
            panic!("shell metadata is answered directly, never queried from a text owner")
        }
    }
}

fn reader_bridge(state: &DesktopState) -> seeddesk_ui::accessibility::Bridge {
    let mut bridge = seeddesk_ui::accessibility::Bridge::new(":1.5", "SeedDesk");
    bridge.update(&reader_windows(state));
    bridge
}

fn heard(state: &DesktopState) -> Vec<Heard> {
    use seeddesk_ui::accessibility::{
        Value, ACCESSIBLE, ROOT, STATE_DEFUNCT, STATE_EDITABLE, STATE_ENABLED, STATE_FOCUSED,
        STATE_SELECTED,
    };
    fn walk(
        bridge: &mut seeddesk_ui::accessibility::Bridge,
        path: &str,
        depth: usize,
        out: &mut Vec<Heard>,
    ) {
        let children = reader_answer(bridge, path, ACCESSIBLE, "GetChildren", vec![]).body[0]
            .as_items()
            .unwrap()
            .iter()
            .map(|reference| {
                reference.as_items().unwrap()[1]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect::<Vec<_>>();
        for child in children {
            let role = reader_answer(bridge, &child, ACCESSIBLE, "GetRoleName", vec![]).body[0]
                .as_str()
                .unwrap()
                .to_owned();
            let name = reader_answer(
                bridge,
                &child,
                "org.freedesktop.DBus.Properties",
                "Get",
                vec![Value::Str(ACCESSIBLE.into()), Value::Str("Name".into())],
            )
            .body[0]
                .as_str()
                .unwrap()
                .to_owned();
            let states = reader_answer(bridge, &child, ACCESSIBLE, "GetState", vec![]).body[0]
                .as_items()
                .unwrap()[0]
                .as_u64()
                .unwrap();
            out.push(Heard {
                depth,
                path: child.clone(),
                role,
                name,
                enabled: states & (1 << STATE_ENABLED) != 0,
                editable: states & (1 << STATE_EDITABLE) != 0,
                defunct: states & (1 << STATE_DEFUNCT) != 0,
                focused: states & (1 << STATE_FOCUSED) != 0,
                selected: states & (1 << STATE_SELECTED) != 0,
            });
            walk(bridge, &child, depth + 1, out);
        }
    }
    let mut bridge = reader_bridge(state);
    let mut out = Vec::new();
    walk(&mut bridge, ROOT, 0, &mut out);
    out
}

fn focused(heard: &[Heard]) -> Vec<&Heard> {
    heard
        .iter()
        .filter(|node| node.depth > 0 && node.focused)
        .collect()
}

pub(crate) fn reader_press_request(
    state: &DesktopState,
    name: &str,
) -> (
    seeddesk_ui::accessibility::Target,
    seeddesk_ui::accessibility::Action,
) {
    try_reader_press_request(state, name)
        .unwrap_or_else(|answer| panic!("{name:?} must be pressable, the engine answered {answer}"))
}

fn try_reader_press_request(
    state: &DesktopState,
    name: &str,
) -> Result<
    (
        seeddesk_ui::accessibility::Target,
        seeddesk_ui::accessibility::Action,
    ),
    String,
> {
    let path = heard(state)
        .into_iter()
        // Skip depth 0 because a window frame can share its control's name.
        .find(|node| node.depth > 0 && node.name == name)
        .unwrap_or_else(|| panic!("the shell must describe {name:?}"))
        .path;
    let mut bridge = reader_bridge(state);
    match reader_call(
        &mut bridge,
        &path,
        "org.a11y.atspi.Action",
        "DoAction",
        vec![seeddesk_ui::accessibility::Value::I32(0)],
    ) {
        seeddesk_ui::accessibility::Reply::Action(target, action) => Ok((target, action)),
        seeddesk_ui::accessibility::Reply::Message(answer) => Err(format!("{answer:?}")),
        seeddesk_ui::accessibility::Reply::TextAction(..)
        | seeddesk_ui::accessibility::Reply::Query(..) => {
            panic!("a shell press dispatches an ordinary action, never a text request")
        }
    }
}

#[test]
fn every_shell_surface_is_one_window_and_no_application_window_is_described_twice() {
    let mut state = desk_state();
    refresh_scene(&mut state);
    let heard = heard(&state);
    let windows = heard
        .iter()
        .filter(|node| node.depth == 0)
        .collect::<Vec<_>>();
    assert!(!windows.is_empty(), "the bar at least is a shell surface");
    assert!(windows.iter().all(|window| window.role == "frame"));
    assert!(
        heard.iter().all(|node| !node.defunct),
        "no live shell control is defunct: {heard:#?}"
    );
    assert!(
        windows
            .iter()
            .all(|window| window.enabled && !window.editable),
        "shell frames are enabled and not editable: {windows:#?}"
    );
    assert!(
        heard
            .iter()
            .all(|node| node.role != "unknown" || node.depth == 0),
        "every shell role is one a reader knows: {heard:#?}"
    );
    for window in &state.windows {
        assert!(
            windows.iter().all(|frame| frame.name != window.title),
            "an application describes its own window: {window:?}"
        );
    }
    assert!(
        focused(&heard).is_empty(),
        "nothing in the shell has the keyboard while an application does: {heard:#?}"
    );
}

#[test]
fn the_start_menu_field_has_the_keyboard_until_the_list_moves_then_the_row_does() {
    let mut state = desk_state();
    toggle_menu(&mut state);
    refresh_scene(&mut state);
    let opened = heard(&state);
    let focus = focused(&opened);
    assert_eq!(focus.len(), 1, "one control has the keyboard: {opened:#?}");
    assert_eq!(focus[0].role, "entry");
    assert_eq!(focus[0].name, "Search programs");
    assert!(
        focus[0].enabled && focus[0].editable && !focus[0].defunct,
        "Start menu search is enabled, editable and not defunct: {focus:#?}"
    );
    assert!(
        opened.iter().any(|node| node.depth == 0
            && node.name == "Start menu"
            && node.focused
            && node.enabled
            && !node.editable),
        "the menu's window is the active one and not editable"
    );

    let (mut state, _, consumed) = press_key(state, MOD_NONE, DOWN_EVDEV_CODE);
    assert!(consumed);
    refresh_scene(&mut state);
    let moved = heard(&state);
    let focus = focused(&moved);
    assert_eq!(focus.len(), 1, "one control has the keyboard: {moved:#?}");
    assert_eq!(focus[0].role, "menu item");
    assert!(focus[0].enabled && !focus[0].editable && !focus[0].defunct);
    assert!(
        focus[0].selected,
        "the focused row is the one the list stands on"
    );
}

#[test]
fn the_switcher_row_it_stands_over_has_the_keyboard() {
    let mut state = desk_state();
    for window in &mut state.windows {
        window.title = format!("Window {}", window.id);
    }
    let mut walking = tab(state, alt());
    refresh_scene(&mut walking);
    let heard = heard(&walking);
    let focus = focused(&heard);
    assert_eq!(focus.len(), 1, "{heard:#?}");
    assert_eq!(focus[0].role, "list item");
    let target = walked_to(&walking);
    let title = walking
        .windows
        .iter()
        .find(|window| window.id == target)
        .map(|window| window.title.clone())
        .unwrap();
    assert_eq!(focus[0].name, title);
}

#[test]
fn a_notification_is_read_out_whole_to_a_screen_reader_and_never_to_the_diagnostics() {
    let _clock = StableTargetClock::new();
    let mut state = desk_state();
    add_notification(
        &mut state,
        published_notification(1, "Backup finished", &[("open", "Open folder")]),
        true,
    );
    refresh_scene(&mut state);
    let heard = heard(&state);
    let notification = heard
        .iter()
        .find(|node| node.role == "notification")
        .unwrap_or_else(|| panic!("the popup is a notification: {heard:#?}"));
    assert_eq!(
        notification.name,
        "Example application: Backup finished: A useful body for the notification center."
    );
    assert!(
        heard
            .iter()
            .any(|node| node.role == "push button" && node.name == "Open folder"),
        "an action is named as the notification declared it: {heard:#?}"
    );
    let diagnostic = serde_json::to_string(&shell_ui_inventory(&state)).unwrap();
    assert!(!diagnostic.contains("Backup finished"));
    assert!(!diagnostic.contains("A useful body"));
}

#[test]
fn the_lock_screen_passphrase_is_a_focused_password_and_a_reader_presses_nothing_there() {
    let mut state = locked_state();
    refresh_scene(&mut state);
    let heard = heard(&state);
    let focus = focused(&heard);
    assert_eq!(focus.len(), 1, "{heard:#?}");
    assert_eq!(focus[0].role, "password text");
    assert!(
        focus[0].enabled && focus[0].editable && !focus[0].defunct,
        "live lock screen passphrase is enabled, editable and not defunct: {focus:#?}"
    );
    assert!(
        heard.iter().any(|node| node.depth == 0
            && node.focused
            && node.name == "Lock screen"
            && node.enabled
            && !node.editable),
        "{heard:#?}"
    );
    // Every button there is either offered to a reader as nothing it may
    // press, or refused when a reader asks.
    let buttons = heard
        .iter()
        .filter(|node| node.role == "push button")
        .collect::<Vec<_>>();
    assert!(
        !buttons.is_empty(),
        "the lock screen has a button: {heard:#?}"
    );
    assert!(
        buttons
            .iter()
            .all(|button| !button.editable && !button.defunct),
        "lock screen buttons are never editable or defunct: {buttons:#?}"
    );
    for button in buttons {
        let Ok((target, action)) = try_reader_press_request(&state, &button.name) else {
            continue;
        };
        let before = state.clone();
        let mut actions = Vec::new();
        assert!(
            !reader_press(
                &mut state,
                &mut actions,
                &desktop_policy(),
                &target,
                &action
            ),
            "a protective curtain answers only the person's own keys: {:?}",
            button.name
        );
        assert!(actions.is_empty());
        assert_eq!(state, before);
    }
}

#[test]
fn a_reader_press_is_the_shell_press_it_stands_for_and_leaves_the_pointer_where_it_was() {
    let mut state = desk_state();
    refresh_scene(&mut state);
    let pointer = state.pointer;
    let (target, action) = reader_press_request(&state, "Menu");
    let mut actions = Vec::new();
    let before = state.clone();
    assert!(!reader_press_if(
        &mut state,
        &mut actions,
        &desktop_policy(),
        &target,
        &action,
        || false
    ));
    assert_eq!(state, before, "a retired connection cannot begin an action");
    assert!(actions.is_empty());
    assert!(reader_press(
        &mut state,
        &mut actions,
        &desktop_policy(),
        &target,
        &action
    ));
    assert!(
        open_menu_output(&state).is_some(),
        "pressing the bar's Menu button opens the Start menu"
    );
    assert_eq!(state.pointer, pointer);

    // A target that no longer stands where it was described is refused.
    let mut moved = target.clone();
    moved.region.spans[0].rectangle.x += 1024 * 400;
    let mut actions = Vec::new();
    assert!(!reader_press(
        &mut state,
        &mut actions,
        &desktop_policy(),
        &moved,
        &action
    ));
}

#[test]
fn the_status_menu_is_read_out_with_the_row_its_arrows_stand_on() {
    let state = narrow_state();
    ordinary_status(&state);
    let Some(StatusArea::Overflow(overflow)) = bar_status(status_output(&state, 0)).status else {
        panic!("a narrow bar stands one button in for the whole group");
    };
    let at = centre_of(overflow);
    let (state, _) = press_button_at(state, at.x, at.y, PRIMARY_POINTER_BUTTON);
    let (_, layout) = open_status_menu(&state).expect("the overflow button opens the menu");
    let read = heard(&state);
    assert!(
        read.iter()
            .any(|node| node.name == "Status menu" && node.role == "menu"),
        "{read:#?}"
    );
    assert_eq!(
        read.iter().filter(|node| node.role == "menu item").count(),
        layout.rows.len(),
        "every entry is read"
    );
    assert!(
        focused(&read).is_empty(),
        "nothing is lit before the arrows walk it"
    );

    let (state, _, consumed) = press_key(state, MOD_NONE, DOWN_EVDEV_CODE);
    assert!(consumed);
    let lit = status_menu_lit(&state, &layout).expect("Down lit a row");
    let read = heard(&state);
    let standing = focused(&read);
    assert_eq!(standing.len(), 1, "{read:#?}");
    assert_eq!(standing[0].name, layout.rows[lit].label);
    assert!(standing[0].selected);
}

#[test]
fn the_sharing_prompt_reads_its_choice_and_how_its_grant_is_pressed() {
    let state = interaction_underlay("consent");
    let read = heard(&state);
    assert!(
        read.iter().any(|node| node.name == "Screenshot request"),
        "the prompt is a window a reader finds: {read:#?}"
    );
    let cards = read
        .iter()
        .filter(|node| node.role == "list item")
        .collect::<Vec<_>>();
    assert!(!cards.is_empty(), "every source is read: {read:#?}");
    assert!(
        cards.iter().all(|card| !card.selected),
        "nothing is chosen yet"
    );

    let picker = generation_state(&state)
        .portal_picker
        .clone()
        .expect("the prompt stands");
    let layout = portal_picker_layout(&state, &picker).expect("the prompt is laid out");
    let at = centre_of(layout.cards[0].rectangle);
    let (state, _) = press_button_at(state, at.x, at.y, PRIMARY_POINTER_BUTTON);
    let read = heard(&state);
    let chosen = read
        .iter()
        .filter(|node| node.role == "list item" && node.selected)
        .collect::<Vec<_>>();
    assert_eq!(chosen.len(), 1, "{read:#?}");
    assert_eq!(chosen[0].name, layout.cards[0].label);
    assert!(
        read.iter().any(|node| node.role == "push button"
            && node.name == "Take screenshot, hold Enter for one second"),
        "the grant says how it is pressed: {read:#?}"
    );
    assert!(
        read.iter()
            .any(|node| node.role == "push button" && node.name == "Cancel"),
        "{read:#?}"
    );
}

#[test]
fn alt_tab_above_an_open_start_menu_gives_the_reader_the_switcher_row() {
    let mut state = desk_state();
    for window in &mut state.windows {
        window.title = format!("Window {}", window.id);
    }
    toggle_menu(&mut state);
    let mut walking = tab(state, alt());
    assert!(
        generation_state(&walking).menu_output.is_some(),
        "the menu remains beneath the switcher"
    );
    refresh_scene(&mut walking);
    let read = heard(&walking);
    let focus = focused(&read);
    assert_eq!(focus.len(), 1, "{read:#?}");
    assert_eq!(focus[0].role, "list item");
    let target = walked_to(&walking);
    let title = walking
        .windows
        .iter()
        .find(|window| window.id == target)
        .unwrap()
        .title
        .clone();
    assert_eq!(focus[0].name, title);
    let mut returned = release_alt(walking);
    refresh_scene(&mut returned);
    let read = heard(&returned);
    let focus = focused(&read);
    assert_eq!(focus.len(), 1, "the retained menu regains focus: {read:#?}");
    assert_eq!(focus[0].name, "Search programs");
}

#[test]
fn reader_secondary_action_opens_only_the_confirmed_program_menu() {
    let mut state = pinnable_state();
    refresh_scene(&mut state);
    let read = heard(&state);
    let name = read
        .iter()
        .find(|node| node.name.ends_with(" window") && node.depth > 0)
        .unwrap()
        .name
        .clone();
    let (target, _) = reader_press_request(&state, &name);
    let pointer = state.pointer;
    let pinned = pinned_programs(&state);
    let mut actions = Vec::new();
    let action = seeddesk_ui::accessibility::Action::ShowContextMenu;
    assert!(reader_press(
        &mut state,
        &mut actions,
        &desktop_policy(),
        &target,
        &action
    ));
    assert!(window_menu_state(&state).is_some());
    assert_eq!(state.pointer, pointer);
    assert_eq!(
        pinned_programs(&state),
        pinned,
        "opening a menu executes no row"
    );
    let mut stale = target;
    stale.region.spans[0].rectangle.x += 400 * SCENE_UNITS_PER_PIXEL;
    assert!(
        !reader_press(&mut state, &mut actions, &desktop_policy(), &stale, &action),
        "the named target must still occupy its described region"
    );
}

#[test]
fn reader_arrival_announces_real_publications_once_and_never_replays_history() {
    use seeddesk_ui::accessibility::{Bridge, Message};
    fn arrivals(events: &[Message]) -> usize {
        events
            .iter()
            .filter(|event| {
                event.member.as_deref() == Some("StateChanged")
                    && event.body.first().and_then(|value| value.as_str()) == Some("showing")
                    && event.body.get(1) == Some(&seeddesk_ui::accessibility::Value::I32(1))
            })
            .count()
    }
    forget_notification_arrivals();
    let mut state = desk_state();
    refresh_scene(&mut state);
    let mut bridge = Bridge::new(":1.51", "SeedDesk");
    assert_eq!(arrivals(&bridge.update(&reader_windows(&state))), 0);
    let message = published_notification(1, "Real new arrival", &[]);
    add_notification(&mut state, message.clone(), true);
    refresh_scene(&mut state);
    let events = bridge.update(&reader_windows(&state));
    assert_eq!(
        arrivals(&events),
        1,
        "a newly created popup frame is eligible after the initial baseline"
    );
    let showing = events
        .iter()
        .position(|event| {
            event.member.as_deref() == Some("StateChanged")
                && event.body.first().and_then(|value| value.as_str()) == Some("showing")
        })
        .unwrap();
    assert!(events[..showing]
        .iter()
        .any(|event| event.member.as_deref() == Some("AddAccessible")));
    assert_eq!(arrivals(&bridge.update(&reader_windows(&state))), 0);
    add_notification(&mut state, message.clone(), true);
    assert_eq!(
        arrivals(&bridge.update(&reader_windows(&state))),
        1,
        "a real repeated publication has a new event identity even when its words are unchanged"
    );
    add_notification(&mut state, message, false);
    assert_eq!(
        arrivals(&bridge.update(&reader_windows(&state))),
        0,
        "a service snapshot is not a new publication"
    );
    update_persistent_state(&mut state, |persistent| persistent.do_not_disturb = true);
    add_notification(
        &mut state,
        published_notification(2, "Quiet arrival", &[]),
        true,
    );
    assert_eq!(arrivals(&bridge.update(&reader_windows(&state))), 0);
    let mut reconnected = Bridge::new(":1.52", "SeedDesk");
    assert_eq!(
        arrivals(&reconnected.update(&reader_windows(&state))),
        0,
        "late adoption or reconnect never speaks history"
    );
    forget_notification_arrivals();
    assert_eq!(
        arrivals(&bridge.update(&reader_windows(&state))),
        0,
        "reload has no fresh producer nonce"
    );
    open_notification_center(&mut state, 0);
    assert_eq!(
        arrivals(&bridge.update(&reader_windows(&state))),
        0,
        "deliberate history review is not an arrival"
    );
}

#[test]
fn idle_reader_coalescer_skips_probes_on_clock_and_fps_ticks_while_updating_clock_and_invalidating_on_changes(
) {
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(|| {
            let _drafts = no_abandoned_draft();
            let _clock = StableTargetClock::new();
            reset_reader_described();

            let initial = realistic_three_monitor_state();
            let display_names = initial
                .displays
                .iter()
                .map(|display| display.name.clone())
                .collect::<Vec<_>>();
            let settle_idle = |exchange: &mut PipeExchange| {
                // Run one Wake to finish window-opening motion and establish
                // initial status readings, then advance past BAR_SETTLE.
                let broker_view = exchange.broker_view.clone();
                exchange.event(
                    &broker_view,
                    DesktopEvent::Wake {
                        elapsed_micros: 1_000_000,
                    },
                );
                fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
                let broker_view = exchange.broker_view.clone();
                exchange.event(
                    &broker_view,
                    DesktopEvent::Wake {
                        elapsed_micros: 1_000_000,
                    },
                );
            };
            let mut exchange = PipeExchange::restored(initial);
            settle_idle(&mut exchange);
            assert_eq!(
                reader_idle_blocker(exchange.held.as_ref().unwrap().view()),
                None,
                "settled 3-monitor idle desktop must be eligible for idle reader reuse"
            );

            let mut t = seeddesk_core::clock::behaviour();
            let mut coalescer = ReaderDescriptionCoalescer::default();
            let mut published: Vec<Vec<seeddesk_ui::accessibility::WindowSnapshot>> = Vec::new();

            // First idle description populates the cache via a full collection.
            {
                let view = exchange.held.as_ref().unwrap().view().clone();
                coalescer.note_answer(false);
                let count = coalescer.work_while_idle_with(
                    &view,
                    || false,
                    || true,
                    || t,
                    |w| published.push(w),
                );
                assert_eq!(count, 1);
                assert!(coalescer.probes_executed() > 0);
                assert_eq!(published[0], reader_windows(&view));
            }
            coalescer.reset_probes_executed();

            // FPS-only Frames update changes scene_id (FPS text), yet performs
            // 0 probes and publishes 0 redundant AT-SPI updates.
            t += Duration::from_secs(1);
            let before_scene_id = exchange.broker_view.scene_id;
            let broker_view = exchange.broker_view.clone();
            exchange.event(
                &broker_view,
                DesktopEvent::Frames {
                    interval_micros: 1_000_000,
                    displays: display_names
                        .iter()
                        .enumerate()
                        .map(|(index, display)| DisplayFrameCount {
                            display: display.clone(),
                            presented: 58 + index as u32,
                        })
                        .collect(),
                },
            );
            assert_ne!(
                exchange.broker_view.scene_id, before_scene_id,
                "FPS change must produce a new scene_id"
            );
            {
                let view = exchange.held.as_ref().unwrap().view().clone();
                coalescer.note_answer(false);
                let count = coalescer.work_while_idle_with(
                    &view,
                    || false,
                    || true,
                    || t,
                    |w| published.push(w),
                );
                assert_eq!(
                    count,
                    0,
                    "FPS-only refresh must not republish unchanged AT-SPI tree (miss={})",
                    coalescer.last_idle_cache_miss()
                );
                assert_eq!(
                    coalescer.probes_executed(),
                    0,
                    "FPS-only refresh must run zero shell inventory probes (miss={})",
                    coalescer.last_idle_cache_miss()
                );
            }

            // 1 Hz Clock tick + caught-up Wake composes the new clock text:
            // must run 0 probes while still publishing the exact updated Clock
            // label across every monitor.
            t += Duration::from_secs(1);
            let before_scene_id = exchange.broker_view.scene_id;
            let broker_view = exchange.broker_view.clone();
            exchange.event(
                &broker_view,
                DesktopEvent::Clock {
                    time: WallClockTime {
                        year: 2026,
                        month: 8,
                        day: 4,
                        hour: 14,
                        minute: 30,
                        second: 2,
                    },
                },
            );
            let broker_view = exchange.broker_view.clone();
            exchange.event(
                &broker_view,
                DesktopEvent::Wake {
                    elapsed_micros: 100_000,
                },
            );
            assert_ne!(
                exchange.broker_view.scene_id, before_scene_id,
                "clock tick + wake must compose a new scene_id"
            );
            {
                let view = exchange.held.as_ref().unwrap().view().clone();
                coalescer.note_answer(false);
                let count = coalescer.work_while_idle_with(
                    &view,
                    || false,
                    || true,
                    || t,
                    |w| published.push(w),
                );
                assert_eq!(count, 1, "clock tick must publish the updated clock time");
                assert_eq!(
                    coalescer.probes_executed(),
                    0,
                    "idle clock tick must reuse cached geometry with zero probes"
                );
                let fresh = reader_windows(&view);
                assert_eq!(published.last().unwrap(), &fresh);
                fn count_matching(
                    nodes: &[CanonicalReaderNode],
                    pred: &impl Fn(&CanonicalReaderNode) -> bool,
                ) -> usize {
                    nodes
                        .iter()
                        .map(|node| usize::from(pred(node)) + count_matching(&node.children, pred))
                        .sum()
                }
                let heard_tree = canonical_reader_tree(published.last().unwrap());
                let clock_labels =
                    count_matching(&heard_tree, &|node| node.name.contains("14:30:02"));
                assert_eq!(
                    clock_labels, 3,
                    "all three monitor bars must publish the exact updated clock reading"
                );
            }

            // Hiding seconds via persistent state invalidates once (re-probing),
            // then a same-minute clock tick runs 0 probes and 0 publishes, while
            // a minute rollover runs 0 probes and 1 exact publish.
            let mut no_seconds = exchange.held.as_ref().unwrap().view().clone();
            update_persistent_state(&mut no_seconds, |persistent| {
                persistent.locale.show_seconds = Some(false);
            });
            refresh_scene(&mut no_seconds);
            let mut exchange = PipeExchange::restored(no_seconds);
            settle_idle(&mut exchange);
            t += Duration::from_secs(1);
            {
                let view = exchange.held.as_ref().unwrap().view().clone();
                coalescer.note_answer(false);
                let count = coalescer.work_while_idle_with(
                    &view,
                    || false,
                    || true,
                    || t,
                    |w| published.push(w),
                );
                assert_eq!(count, 1);
                assert!(coalescer.probes_executed() > 0);
            }
            coalescer.reset_probes_executed();

            t += Duration::from_secs(1);
            let broker_view = exchange.broker_view.clone();
            exchange.event(
                &broker_view,
                DesktopEvent::Clock {
                    time: WallClockTime {
                        year: 2026,
                        month: 8,
                        day: 4,
                        hour: 14,
                        minute: 30,
                        second: 3,
                    },
                },
            );
            let broker_view = exchange.broker_view.clone();
            exchange.event(
                &broker_view,
                DesktopEvent::Wake {
                    elapsed_micros: 100_000,
                },
            );
            {
                let view = exchange.held.as_ref().unwrap().view().clone();
                coalescer.note_answer(false);
                let count = coalescer.work_while_idle_with(
                    &view,
                    || false,
                    || true,
                    || t,
                    |w| published.push(w),
                );
                assert_eq!(
                    count, 0,
                    "hidden-seconds clock tick within the same minute must not republish"
                );
                assert_eq!(coalescer.probes_executed(), 0);
            }

            t += Duration::from_secs(1);
            let broker_view = exchange.broker_view.clone();
            exchange.event(
                &broker_view,
                DesktopEvent::Clock {
                    time: WallClockTime {
                        year: 2026,
                        month: 8,
                        day: 4,
                        hour: 14,
                        minute: 31,
                        second: 0,
                    },
                },
            );
            let broker_view = exchange.broker_view.clone();
            exchange.event(
                &broker_view,
                DesktopEvent::Wake {
                    elapsed_micros: 100_000,
                },
            );
            {
                let view = exchange.held.as_ref().unwrap().view().clone();
                coalescer.note_answer(false);
                let count = coalescer.work_while_idle_with(
                    &view,
                    || false,
                    || true,
                    || t,
                    |w| published.push(w),
                );
                assert_eq!(count, 1, "minute rollover must publish the new clock time");
                assert_eq!(coalescer.probes_executed(), 0);
                assert_eq!(published.last().unwrap(), &reader_windows(&view));
            }

            // Semantic / structural changes must invalidate the idle cache and
            // run a fresh full probe matching reader_windows exactly:
            // 1) Keyboard focus ring (Super+B).
            t += Duration::from_secs(1);
            let mut ring_input = exchange.held.as_ref().unwrap().view().clone();
            refresh_scene(&mut ring_input);
            let (ring_state, _, consumed) = ring_key(ring_input, super_b(), FOCUS_BAR_EVDEV_CODE);
            assert!(consumed);
            let ring_view = ring_state.for_generation();
            {
                coalescer.note_answer(true);
                let count = coalescer.work_while_idle_with(
                    &ring_view,
                    || false,
                    || true,
                    || t,
                    |w| published.push(w),
                );
                assert_eq!(count, 1);
                assert!(
                    coalescer.probes_executed() > 0,
                    "entering keyboard ring focus must invalidate the idle cache"
                );
                assert_eq!(published.last().unwrap(), &reader_windows(&ring_view));
            }

            // Escape exits ring focus -> back to clean idle desktop -> re-caches.
            t += Duration::from_secs(1);
            let (exited_state, _, consumed) = ring_key(ring_state, MOD_NONE, ESCAPE_EVDEV_CODE);
            assert!(consumed);
            let exited_view = exited_state.for_generation();
            {
                coalescer.note_answer(true);
                assert_eq!(
                    coalescer.work_while_idle_with(
                        &exited_view,
                        || false,
                        || true,
                        || t,
                        |w| published.push(w),
                    ),
                    1
                );
            }
            coalescer.reset_probes_executed();

            // 2) Opening Start menu invalidates the idle cache.
            t += Duration::from_secs(1);
            let mut menu_state = exchange.held.as_ref().unwrap().view().clone();
            toggle_menu(&mut menu_state);
            refresh_scene(&mut menu_state);
            let menu_view = menu_state.for_generation();
            coalescer.note_answer(true);
            assert_eq!(
                coalescer.work_while_idle_with(
                    &menu_view,
                    || false,
                    || true,
                    || t,
                    |w| published.push(w),
                ),
                1
            );
            assert!(
                coalescer.probes_executed() > 0,
                "opening Start menu must invalidate the idle cache"
            );
            assert_eq!(published.last().unwrap(), &reader_windows(&menu_view));

            // 3) Adding a notification popup invalidates and publishes full text.
            t += Duration::from_secs(1);
            let mut notif_state = exchange.held.as_ref().unwrap().view().clone();
            add_notification(
                &mut notif_state,
                published_notification(9, "Sync finished", &[("open", "Inspect")]),
                true,
            );
            refresh_scene(&mut notif_state);
            let notif_view = notif_state.for_generation();
            coalescer.reset_probes_executed();
            coalescer.note_answer(false);
            assert_eq!(
                coalescer.work_while_idle_with(
                    &notif_view,
                    || false,
                    || true,
                    || t,
                    |w| published.push(w),
                ),
                1
            );
            assert!(
                coalescer.probes_executed() > 0,
                "a notification popup must invalidate the idle cache"
            );
            assert_eq!(published.last().unwrap(), &reader_windows(&notif_view));

            // 4) Clock tick while Calendar is open must still re-probe.
            t += Duration::from_secs(1);
            let mut cal_input = exchange.held.as_ref().unwrap().view().clone();
            refresh_scene(&mut cal_input);
            let mut cal_state = open_calendar_panel(cal_input);
            refresh_scene(&mut cal_state);
            let mut cal_exchange = PipeExchange::restored(cal_state);
            fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
            assert!(bar_settle_wait().is_none());
            {
                let view = cal_exchange.held.as_ref().unwrap().view().clone();
                coalescer.note_answer(false);
                assert_eq!(
                    coalescer.work_while_idle_with(
                        &view,
                        || false,
                        || true,
                        || t,
                        |w| published.push(w),
                    ),
                    1
                );
            }
            coalescer.reset_probes_executed();
            t += Duration::from_secs(1);
            let broker_view = cal_exchange.broker_view.clone();
            cal_exchange.event(
                &broker_view,
                DesktopEvent::Clock {
                    time: WallClockTime {
                        year: 2026,
                        month: 8,
                        day: 4,
                        hour: 14,
                        minute: 32,
                        second: 0,
                    },
                },
            );
            let broker_view = cal_exchange.broker_view.clone();
            cal_exchange.event(
                &broker_view,
                DesktopEvent::Wake {
                    elapsed_micros: 100_000,
                },
            );
            {
                let view = cal_exchange.held.as_ref().unwrap().view().clone();
                coalescer.note_answer(false);
                assert_eq!(
                    coalescer.work_while_idle_with(
                        &view,
                        || false,
                        || true,
                        || t,
                        |w| published.push(w),
                    ),
                    1
                );
                assert!(
                    coalescer.probes_executed() > 0,
                    "clock ticks while Calendar is open must not use the idle cache"
                );
                assert_eq!(published.last().unwrap(), &reader_windows(&view));
            }
        })
        .unwrap()
        .join()
        .unwrap();
}
