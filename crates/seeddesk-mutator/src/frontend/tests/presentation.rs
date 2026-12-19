//! Verifies presented window pixels by reading committed SHM buffers via frontend/headless/desk.rs
//! (scale, key repeat, clipboard). Replaces Mutator VM window screendumps; only real-broker
//! scan-out of the bar remains in a guest.

use super::*;
use crate::frontend::headless::{colors_match, HeadlessMutator, DESK_WINDOW_SIZE};

/// An agent's speech bubble, mirrored in the VM layer's screendump checks.
fn agent_bubble() -> Color {
    themed(|palette| palette.transcript.answer_bubble)
}
/// The one text drawn in this colour is a provider command.
fn command_text() -> Color {
    themed(|palette| palette.transcript.provider_activity_command)
}
fn activity_toggle_fill() -> Color {
    themed(|palette| palette.transcript.small_control)
}
fn selection_band() -> Color {
    themed(|palette| palette.window.selection)
}
fn caret() -> Color {
    themed(|palette| palette.field.caret)
}

fn diagnostics_matching(prefix: &str) -> Vec<String> {
    crate::recorded_diagnostics()
        .into_iter()
        .filter(|line| line.starts_with(prefix))
        .collect()
}

#[test]
fn the_window_draws_at_the_render_scale_of_its_display() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    window.draw();
    let unscaled = window.window_frame();
    assert_eq!((unscaled.width, unscaled.height), DESK_WINDOW_SIZE);
    assert_eq!(unscaled.logical, Some(DESK_WINDOW_SIZE));

    window.set_scale(1.5);
    window.draw();
    let scaled = window.window_frame();
    assert_eq!((scaled.width, scaled.height), (1920, 1200));
    assert_eq!(scaled.logical, Some(DESK_WINDOW_SIZE));
    assert!(scaled.sequence > unscaled.sequence);
    assert!(
        diagnostics_matching("mutator_window_scale ")
            .iter()
            .any(|line| line == "mutator_window_scale scale=1.5 device=1920x1200\n"),
        "the window never said it learned the display's scale"
    );
}

#[test]
fn the_picker_draws_every_backend_and_its_choice_leaves_a_deferred_chat() {
    seeddesk_test_seal::seal_test!();
    let (temporary, repository) = test_repository_with_providers();
    let mut window = HeadlessMutator::open_in(temporary, repository.clone());
    window.focus();
    window.click_area(new_chat_button_area(window.mutator.sidebar_width));
    window.settle_filesystem();
    assert!(
        window.mutator.picker.is_some(),
        "New chat offered no picker"
    );
    window.draw();
    let picker = window.window_frame();
    let accent = |backend: Backend| picker.count_color(None, backend.accent(), 2);
    assert!(accent(Backend::Codex) > 500, "{}", accent(Backend::Codex));
    assert!(accent(Backend::Claude) > 20, "{}", accent(Backend::Claude));
    assert!(accent(Backend::Gemini) > 20, "{}", accent(Backend::Gemini));

    window.press_key(Keysym::Return, None);
    window.settle_filesystem();
    assert!(window.mutator.picker.is_none());
    let index = window.mutator.active_chat.expect("the chosen chat is open");
    let entry = &window.mutator.chats[index];
    let identity = entry.identity().to_owned();
    let branch = entry.shared.branch.clone();
    assert_eq!(entry.chat.agent.diagnostic_backend(), "codex");
    assert!(
        !window
            .mutator
            .chat_store
            .read_chat_workspace_materialized(&identity)
            .unwrap(),
        "choosing a model made the chat's worktree"
    );
    assert!(window.mutator.chats[index].shared.host.is_none());
    assert!(
        !entry
            .worktree_path()
            .try_exists()
            .expect("observe the planned worktree"),
        "choosing a model created the recorded worktree directory"
    );
    assert!(
        window.host_request().is_none(),
        "choosing a model asked a host"
    );
    assert!(
        !Command::new("git")
            .arg("-C")
            .arg(&repository)
            .args(["show-ref", "--verify", "--quiet"])
            .arg(format!("refs/heads/{branch}"))
            .status()
            .expect("run git")
            .success(),
        "choosing a model made the chat's branch"
    );
}

/// Checks that only enabled backends appear in New chat and handover rows, and disabling a backend
/// while the picker is open moves the highlight onto a remaining tile.
#[test]
fn the_picker_and_the_handover_row_offer_only_enabled_backends() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    // The window never takes the usage reading up, so no provider CLI runs.
    window.mutator.usage_polling = UsagePolling::Stopped;
    let set = |window: &mut HeadlessMutator, backend: Backend, enabled: bool| {
        window
            .mutator
            .settings_store
            .set_provider_enabled(backend, enabled)
            .expect("change a provider");
        // The window reads Settings again at its next usage refresh, which
        // the manual clock never reaches by itself: make it due now.
        window.mutator.next_usage_refresh = seeddesk_core::clock::behaviour();
        window.mutator.poll_usage();
        window.settle_filesystem();
    };
    set(&mut window, Backend::Codex, true);
    set(&mut window, Backend::Claude, true);
    window.focus();
    window.click_area(new_chat_button_area(window.mutator.sidebar_width));
    window.settle_filesystem();
    assert_eq!(
        window.mutator.picker,
        Some(PickerChoice::Single(AgentModel::first_offered(
            Backend::Codex
        ))),
        "the picker opens on its first tile"
    );

    set(&mut window, Backend::Codex, false);
    let claude = AgentModel::ALL
        .into_iter()
        .filter(|model| model.backend() == Some(Backend::Claude) && !model.is_security_model())
        .collect::<Vec<_>>();
    assert!(claude.len() > 1);
    assert_eq!(
        window.mutator.picker,
        Some(PickerChoice::Single(claude[0])),
        "a highlight whose tile left stands on the first tile left"
    );
    let layout = window.mutator.picker_layout();
    let mut expected = claude
        .iter()
        .copied()
        .map(PickerChoice::Single)
        .collect::<Vec<_>>();
    expected.push(PickerChoice::Mixed);
    assert_eq!(
        layout
            .options
            .iter()
            .map(|(choice, _)| *choice)
            .collect::<Vec<_>>(),
        expected
    );
    window.draw();
    let frame = window.window_frame();
    assert!(frame.count_color(Some(layout.card), Backend::Claude.accent(), 2) > 20);
    for backend in [Backend::Codex, Backend::Gemini] {
        assert_eq!(
            frame.count_color(Some(layout.card), backend.accent(), 2),
            0,
            "the picker drew {backend:?}, which is not set up"
        );
    }
    window.press_key(Keysym::Right, None);
    assert_eq!(window.mutator.picker, Some(PickerChoice::Single(claude[1])));
    for &(choice, area) in &layout.options {
        let center = middle(area);
        assert_eq!(
            window.mutator.click_target(center),
            Some(match choice {
                PickerChoice::Single(model) => ClickTarget::ChooseAgent(model),
                PickerChoice::Mixed => ClickTarget::ChooseMixed,
            })
        );
    }
    window.press_key(Keysym::Escape, None);
    assert!(window.mutator.picker.is_none());

    let index = window.store_mixed_chat("00000000000000000000000000000154");
    window.mutator.select_chat(index);
    window.draw();
    let width = i32::try_from(window.mutator.width).unwrap();
    let height = i32::try_from(window.mutator.height).unwrap();
    let rows = window.mutator.field_rows();
    let sidebar = window.mutator.sidebar_width;
    let buttons = handover_layout(
        sidebar,
        width,
        height,
        rows,
        &window.mutator.shown_handover_models().unwrap(),
    );
    assert_eq!(
        buttons.iter().map(|(model, _)| *model).collect::<Vec<_>>(),
        claude
    );
    for &(model, area) in &buttons {
        assert_eq!(
            window.mutator.click_target(middle(area)),
            Some(ClickTarget::HandTurn(model))
        );
    }
    let band = Area {
        x: sidebar,
        y: handover_row_top(height, rows),
        width: width - sidebar,
        height: handover_band(),
    };
    let frame = window.window_frame();
    let shown = |backend: Backend| {
        let accent = backend.accent();
        frame.count_color(Some(band), accent, 2)
            + frame.count_color(
                Some(band),
                mix_color(
                    accent,
                    themed(|palette| palette.transcript.handover_tile_dimmed),
                    0.55,
                ),
                2,
            )
    };
    assert!(
        shown(Backend::Claude) > 0,
        "the Claude buttons carry their dot"
    );
    for backend in [Backend::Codex, Backend::Gemini] {
        assert_eq!(
            shown(backend),
            0,
            "the handover row drew {backend:?}, which is not set up"
        );
    }
}

fn activity_conversation(window: &mut HeadlessMutator) -> usize {
    let index = window.store_chat("00000000000000000000000000000153");
    window.mutator.select_chat(index);
    window.focus();
    let chat = &mut window.mutator.chats[index].chat;
    chat.messages = [
        (
            Speaker::User,
            "Check this part of the conversation.\n".repeat(40),
        ),
        (Speaker::Agent, "Before the calls".into()),
        (Speaker::Agent, "After the calls".into()),
    ]
    .into_iter()
    .map(|(speaker, text)| test_message(speaker, text))
    .collect();
    for call in 0..44 {
        let mut event = ActivityEvent {
            model: AgentModel::CodexSol,
            backend: RecordedBackend::Codex,
            turn: 1,
            call: format!("call-{call}"),
            status: ActivityStatus::Started,
            category: Some(ActivityCategory::Shell),
            tool: Some("shell".into()),
            summary: Some("Checking".into()),
            command: Some("printf 'kept command'".into()),
            command_truncated: false,
            commentary: None,
            target: None,
            result_bytes: None,
            after_transcript_ordinal: Some(2),
            at_unix_ms: call,
        };
        assert!(chat.activity.apply(&event));
        event.status = ActivityStatus::Completed;
        event.after_transcript_ordinal = None;
        assert!(chat.activity.apply(&event));
    }
    index
}

fn activity_toggle(window: &HeadlessMutator) -> Area {
    let chat = &window.mutator.active_entry().unwrap().chat;
    let layout = layout_transcript(
        &window.mutator.font,
        chat,
        window.mutator.sidebar_width,
        window.mutator.width as i32,
        window.mutator.question_transcript_height(),
        window.mutator.transcript_top(),
        false,
        None,
        window.mutator.field_rows(),
        window.mutator.scale,
    );
    let controls = layout
        .visible_blocks(layout.offset_from_end(chat.scroll))
        .filter_map(|(index, y)| {
            layout.blocks.get(index).and_then(|block| {
                block.activity_after.as_ref().map(|_| {
                    provider_activity_toggle_area(
                        window.mutator.sidebar_width,
                        window.mutator.width as i32,
                        y + block.block_height,
                    )
                })
            })
        })
        .collect::<Vec<_>>();
    assert_eq!(controls.len(), 1, "one Show/Hide control for the run");
    controls[0]
}

#[test]
fn provider_activity_is_drawn_between_its_messages_expands_and_scrolls_with_the_wheel() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    activity_conversation(&mut window);
    window.draw();
    let collapsed = window.window_frame();
    let toggle = activity_toggle(&window);
    assert!(
        collapsed.count_color(Some(toggle), activity_toggle_fill(), 2)
            > usize::try_from(toggle.width * toggle.height / 2).unwrap(),
        "the Show control is not drawn where it stands: {toggle:?}"
    );
    let collapsed_commands = collapsed.count_color(None, command_text(), 2);
    assert!(
        collapsed_commands < 30,
        "a collapsed run drew its commands: {collapsed_commands} pixels"
    );
    // An agent bubble ends just above the control and the next begins just
    // below it.
    let transcript = |top: i32, height: i32| Area {
        x: window.mutator.sidebar_width,
        y: top,
        width: window.mutator.width as i32 - window.mutator.sidebar_width,
        height,
    };
    let above = collapsed
        .bounds(Some(transcript(toggle.y - 100, 100)), |color| {
            colors_match(color, agent_bubble(), 0)
        })
        .expect("no agent bubble stands above the Show control");
    let below = collapsed
        .bounds(Some(transcript(toggle.y + toggle.height, 100)), |color| {
            colors_match(color, agent_bubble(), 0)
        })
        .expect("no agent bubble stands below the Show control");
    assert!(
        above.width >= 100 && below.width >= 100,
        "{above:?} {below:?}"
    );

    window.click_area(toggle);
    window.draw();
    let expanded = window.window_frame();
    assert!(
        expanded.count_color(None, command_text(), 2) >= collapsed_commands + 30,
        "expanding the run drew no command"
    );
    let expanded_toggle = activity_toggle(&window);

    let reading = (
        f64::from(expanded_toggle.x - 100),
        f64::from(expanded_toggle.y + expanded_toggle.height / 2),
    );
    window.wheel(reading, 1);
    window.draw();
    let scrolled = window.window_frame();
    assert!(scrolled.count_color(None, command_text(), 2) >= 30);
    assert!(
        scrolled.differing_pixels(&expanded, None) > 1_000,
        "one wheel notch moved nothing"
    );
    assert!(
        activity_toggle(&window).y <= expanded_toggle.y - 30,
        "the wheel did not move the expanded commands with the transcript"
    );
}

/// SeedDesk only sends the initial key press plus repeat delay and rate; the window drives held-key
/// repeat on its own behaviour clock. Verifies Backspace repeat on both the message field and the
/// New App form title.
#[test]
fn a_held_backspace_repeats_on_the_schedule_the_desktop_announced() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open_with_providers();
    assert_eq!(
        window.mutator.repeat_schedule,
        Some(RepeatSchedule {
            delay: Duration::from_millis(600),
            interval: Duration::from_millis(40),
        }),
        "the window did not take the schedule the desk announced"
    );
    let index = window.store_chat("00000000000000000000000000000154");
    window.mutator.select_chat(index);
    window.focus();
    window.press_key(Keysym::a, Some(&"a".repeat(20)));
    let field = |window: &HeadlessMutator| window.mutator.chats[index].chat.input.text().len();
    assert_eq!(field(&window), 20);

    let step = Duration::from_millis(16);
    window.hold_key(Keysym::BackSpace, None);
    assert_eq!(field(&window), 19, "the press itself deletes one");
    window.hold_for(Duration::from_millis(599), step);
    assert_eq!(field(&window), 19, "a repetition came before the delay");
    window.hold_for(Duration::from_millis(1), step);
    assert_eq!(field(&window), 18);
    window.hold_for(Duration::from_millis(679), step);
    assert_eq!(field(&window), 2, "{} repetitions", 19 - field(&window));
    window.hold_for(Duration::from_millis(41), step);
    assert_eq!(field(&window), 0);
    window.release_key();

    window.click_area(new_app_button_area(window.mutator.sidebar_width));
    let form = window
        .mutator
        .picker_layout()
        .form
        .expect("the New App form");
    window.click_area(form.title);
    window.press_key(Keysym::a, Some("appname"));
    let title = |window: &HeadlessMutator| {
        window
            .mutator
            .new_app
            .as_ref()
            .expect("the New App form stands")
            .title
            .text()
            .to_owned()
    };
    window.hold_key(Keysym::BackSpace, None);
    assert_eq!(title(&window), "appnam");
    window.hold_for(Duration::from_millis(799), step);
    assert_eq!(title(&window), "a");
    window.hold_for(Duration::from_millis(1), step);
    assert_eq!(title(&window), "");
    window.release_key();
    window.press_key(Keysym::Escape, None);
    assert!(window.mutator.new_app.is_none());
    assert!(
        window.mutator.chats.len() == 1,
        "the held key created a chat"
    );
}

fn picture_png(width: u32, height: u32, rgb: impl Fn(u32, u32) -> [u8; 3]) -> Vec<u8> {
    let mut rgba = Vec::with_capacity(usize::try_from(width * height * 4).unwrap());
    for y in 0..height {
        for x in 0..width {
            let [r, g, b] = rgb(x, y);
            rgba.extend_from_slice(&[r, g, b, 255]);
        }
    }
    seeddesk_core::png::encode_rgba(width, height, &rgba).expect("encode fixture PNG")
}

/// Verifies Ctrl+V reads a clipboard PNG, writes it byte-for-byte to the chat's attachment store,
/// inserts one placeholder char plus a trailing space in the draft, and removes it with one
/// Backspace.
#[test]
fn a_pasted_picture_becomes_an_attachment_drawn_in_the_draft_as_one_character() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    let identity = "00000000000000000000000000000155";
    let index = window.store_chat(identity);
    window.mutator.select_chat(index);
    window.focus();
    window.draw();
    let field = Area {
        x: window.mutator.sidebar_width,
        y: window.mutator.height as i32 - 300,
        width: window.mutator.width as i32 - window.mutator.sidebar_width,
        height: 300,
    };
    let empty = window.window_frame();
    let picture = picture_png(160, 100, |x, y| {
        [
            u8::try_from(x % 256).unwrap(),
            u8::try_from(y % 256).unwrap(),
            u8::try_from((x * 7 + y * 3) % 256).unwrap(),
        ]
    });
    window.offer_selection(&[
        ("image/png", &picture),
        ("text/plain;charset=utf-8", b"not the picture"),
    ]);
    window.ctrl_key(Keysym::v);
    let read = format!("mutator_clipboard_read chat={identity} ");
    window.run_until("the paste to read the clipboard", |_| {
        !diagnostics_matching(&read).is_empty()
    });
    assert_eq!(
        window.selection_reads(),
        ["image/png"],
        "the paste read the copy as something other than its picture"
    );
    let attached = format!("mutator_clipboard_attachment chat={identity} ");
    let checkpointed = format!("mutator_frontend_attachment_checkpointed chat={identity} ");
    window.run_until("the pasted picture to be attached and checkpointed", |_| {
        !diagnostics_matching(&attached).is_empty()
            && !diagnostics_matching(&checkpointed).is_empty()
    });
    let line = diagnostics_matching(&attached).pop().unwrap();
    let field_of = |name: &str| {
        line.split_whitespace()
            .find_map(|field| field.strip_prefix(name))
            .unwrap_or_else(|| panic!("{line} names no {name}"))
            .to_owned()
    };
    assert_eq!(field_of("bytes="), picture.len().to_string());
    let path = PathBuf::from(field_of("path="));
    let store = window
        .mutator
        .chat_store
        .shared_state_directory
        .join("mutator-attachments")
        .join(identity);
    assert!(
        path.starts_with(&store),
        "{} is outside the chat's attachment store {}",
        path.display(),
        store.display()
    );
    assert!(!path.exists(), "the unsent picture stays private");
    assert_eq!(
        fs::read(crate::attachments::draft_attachment_source(&path).unwrap()).unwrap(),
        picture,
        "the attachment is not the picture"
    );
    let (drawn_width, drawn_height) = field_of("drawn=")
        .split_once('x')
        .map(|(width, height)| {
            (
                width.parse::<usize>().unwrap(),
                height.parse::<usize>().unwrap(),
            )
        })
        .expect("the picture was drawn, not attached by its path");
    let draft = |window: &HeadlessMutator| window.mutator.chats[index].chat.input.text().to_owned();
    assert_eq!(draft(&window).chars().count(), 2, "{:?}", draft(&window));
    assert!(draft(&window).ends_with(' '));

    window.press_key(Keysym::BackSpace, None);
    assert_eq!(draft(&window).chars().count(), 1, "{:?}", draft(&window));
    window.draw();
    let drawn = window.window_frame();
    let changed = drawn.differing_pixels(&empty, Some(field));
    assert!(
        changed >= drawn_width * drawn_height / 2,
        "a {drawn_width}x{drawn_height} picture changed {changed} pixels of the field"
    );

    window.press_key(Keysym::BackSpace, None);
    assert!(
        draft(&window).is_empty(),
        "one Backspace left {:?}",
        draft(&window)
    );
    window.draw();
    // What the field draws once the picture is gone is the empty field again,
    // up to the caret and hint it stands beside: nothing of the picture.
    let cleared = window.window_frame().differing_pixels(&empty, Some(field));
    assert!(
        cleared * 4 < changed,
        "the deleted picture left {cleared} of its {changed} pixels behind"
    );
}

#[test]
fn the_message_field_draws_its_caret_selection_and_second_line_where_they_stand() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    let index = window.store_chat("00000000000000000000000000000156");
    window.mutator.select_chat(index);
    window.focus();
    let field_area = |window: &HeadlessMutator| Area {
        x: window.mutator.sidebar_width,
        y: window.mutator.height as i32 - 120,
        width: window.mutator.width as i32 - window.mutator.sidebar_width,
        height: 120,
    };
    let caret = |window: &mut HeadlessMutator| {
        window.mutator.frames.invalidate();
        window.draw();
        window
            .window_frame()
            .bounds(Some(field_area(window)), |color| {
                colors_match(color, caret(), 0)
            })
    };
    let empty = caret(&mut window).expect("the empty field shows its caret");
    window.press_key(Keysym::a, Some(&"a".repeat(20)));
    let typed = caret(&mut window).expect("the caret stands after typing");
    assert!(typed.x >= empty.x + 150, "{empty:?} {typed:?}");
    assert_eq!((typed.y, typed.height), (empty.y, empty.height));

    let mut phases = Vec::new();
    for _ in 0..12 {
        window.advance(Duration::from_millis(100));
        window.mutator.blink_caret();
        phases.push(caret(&mut window).is_some());
    }
    assert!(
        phases.contains(&false) && phases.contains(&true),
        "{phases:?}"
    );

    for _ in 0..3 {
        window.press_key(Keysym::Left, None);
    }
    let moved = caret(&mut window).expect("the caret stands after moving");
    assert!(moved.x < typed.x);
    window.press_key(Keysym::End, None);
    for _ in 0..20 {
        window.press_key(Keysym::BackSpace, None);
    }
    let emptied = caret(&mut window).expect("an emptied field shows its caret");
    assert_eq!(emptied, empty);

    let words = "aaaaaaaaaa      bbbbbbbbbb";
    window.press_key(Keysym::a, Some(words));
    window.draw();
    let standing =
        window
            .window_frame()
            .count_color(Some(field_area(&window)), selection_band(), 2);
    let on_first_word = (
        f64::from(empty.x) + 20.0,
        f64::from(empty.y + empty.height / 2),
    );
    window.double_click(on_first_word);
    window.draw();
    let text = window.mutator.chats[index].chat.input.text().to_owned();
    let selected = window.mutator.chats[index]
        .chat
        .input
        .selected_text()
        .expect("the double click selected something")
        .to_owned();
    assert_eq!(selected, "aaaaaaaaaa", "of {text:?}");
    let painted = window
        .window_frame()
        .count_color(Some(field_area(&window)), selection_band(), 2);
    assert!(painted > standing + 200, "{painted} against {standing}");
    window.ctrl_key(Keysym::a);
    window.press_key(Keysym::BackSpace, None);
    assert!(window.mutator.chats[index].chat.input.text().is_empty());

    window.press_key(Keysym::a, Some("a"));
    shift_key(&mut window, Keysym::Return);
    assert_eq!(window.mutator.chats[index].chat.input.text(), "a\n");
    assert!(
        window.host_request().is_none(),
        "Shift+Enter sent the draft"
    );
    let second_line = caret(&mut window).expect("the caret stands on the new row");
    assert_eq!(
        (second_line.x, second_line.y),
        (empty.x, empty.y),
        "the row being written on moved"
    );
    let written_above = window.window_frame().count(
        Some(Area {
            x: empty.x,
            y: empty.y - input_line_height(),
            width: 40,
            height: empty.height,
        }),
        |color| color != window_background(&window, empty),
    );
    assert!(written_above > 0, "the first row's text is gone");
}

fn window_background(window: &HeadlessMutator, caret: Area) -> Color {
    window
        .window_frame()
        .pixel(
            u32::try_from(caret.x + 30).unwrap(),
            u32::try_from(caret.y + caret.height / 2).unwrap(),
        )
        .0
}

#[test]
fn usage_panel_refolds_on_resize_and_updates_stale_timers_from_cache() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open_with_providers();
    window.mutator.usage_polling = UsagePolling::Stopped;
    window.mutator.readiness.usage = false;
    window.mutator.next_usage_refresh =
        seeddesk_core::clock::behaviour() + Duration::from_secs(3600);

    let now = now_unix_ms();
    let sample_windows = || {
        vec![
            seeddesk_workflow::provider_usage::UsageWindow {
                label: "weekly".to_owned(),
                scope: None,
                used_percent: 25,
                resets_at_unix_ms: Some(now + 4 * 24 * 3600 * 1000),
            },
            seeddesk_workflow::provider_usage::UsageWindow {
                label: "5h".to_owned(),
                scope: None,
                used_percent: 40,
                resets_at_unix_ms: Some(now + 2 * 3600 * 1000),
            },
        ]
    };
    let mut gemini_accounts = ProviderAccounts::new(AccountProvider::Gemini.label());
    gemini_accounts.accounts[0]
        .usage
        .record_reading(sample_windows(), now);
    for i in 1..=12 {
        let mut added = ProviderAccount::default_account(AccountProvider::Gemini.label());
        added.id = format!("{i:032x}");
        added.label = format!("gemini-{i}@example.invalid");
        added.identity = Some(added.id.clone());
        added.usage.record_reading(sample_windows(), now);
        gemini_accounts.accounts.push(added);
    }
    let mut snapshot = seeddesk_workflow::provider_usage::UsageSnapshot::default();
    snapshot.codex.record_reading(sample_windows(), now);
    snapshot.claude.record_reading(sample_windows(), now);
    snapshot.gemini.record_reading(sample_windows(), now);

    window.mutator.usage_cache = Some((
        UsageReading::Published(Box::new(snapshot), None, None),
        vec![
            (
                AccountProvider::Codex,
                ProviderAccounts::new(AccountProvider::Codex.label()),
            ),
            (
                AccountProvider::Claude,
                ProviderAccounts::new(AccountProvider::Claude.label()),
            ),
            (AccountProvider::Gemini, gemini_accounts),
        ],
    ));
    window.resize(1280, 960);
    window.mutator.refresh_usage_view_from_cache();
    let tall_rows = window.mutator.usage.len();
    assert!(
        tall_rows >= 5,
        "tall window should show unfolded accounts, got {tall_rows}"
    );
    assert!(
        window.mutator.usage.iter().all(|row| row.stale.is_none()),
        "freshly published usage rows are not stale"
    );

    // Shrinking the window re-folds the usage panel from usage_cache with no disk read.
    window.resize(1280, 420);
    let short_rows = window.mutator.usage.len();
    assert!(
        short_rows < tall_rows,
        "shrinking window should fold usage rows ({short_rows} vs {tall_rows})"
    );
    assert!(
        !window.mutator.workers.filesystem.pending("usage-read"),
        "resize should refold from cache without queueing a disk read"
    );

    // Advancing the clock past staleness updates the displayed rows from usage_cache.
    window.advance(Duration::from_secs(3600));
    window.mutator.poll_usage();
    assert!(
        window.mutator.usage.iter().any(|row| row.stale.is_some()),
        "advancing the clock should mark cached usage rows stale without disk writes"
    );
    assert!(
        !window.mutator.workers.filesystem.pending("usage-read"),
        "clock refresh must not queue a disk read"
    );
}

#[test]
fn duplicate_and_new_app_pickers_redirect_to_providers_when_none_enabled() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    assert!(window.mutator.settings.enabled_providers.is_empty());
    let index = window.store_chat("00000000000000000000000000000199");
    let identity = window.mutator.chats[index].identity().to_owned();
    window.mutator.select_chat(index);

    window.mutator.open_duplicate_picker(identity);
    assert!(window.mutator.picker.is_none());
    assert!(window.mutator.settings_open);
    assert_eq!(window.mutator.settings.page, SettingsPage::Providers);

    window.mutator.leave_settings();
    assert!(!window.mutator.settings_open);

    window.mutator.open_new_app_picker();
    assert!(window.mutator.picker.is_none());
    assert!(window.mutator.new_app.is_none());
    assert!(window.mutator.settings_open);
    assert_eq!(window.mutator.settings.page, SettingsPage::Providers);
}
