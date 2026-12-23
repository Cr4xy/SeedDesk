use super::*;
use crate::hardware_evidence::{Absence, FallbackCause, Freshness, ObservedBuild, Verdict};
use crate::release_checks::{
    parse_checks, standing, standing_with_details, CommitCounts, LoopStatus, ReleaseGateView,
};
use std::path::PathBuf;

const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const OLDER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn run(id: u64, state: &str, commit: &str, runs: u32, attempts: usize) -> Run {
    let attempts = (1..=attempts)
        .map(|number| {
            format!(
                r#"{{"number": {number}, "state": "{state}", "steps": [{{"command": ["true"],
                    "exit_code": {exit}, "log": null, "artifacts": null,
                    "failures": {failures}}}]}}"#,
                exit = if state == "failed" { "1" } else { "null" },
                failures = if state == "failed" {
                    r#"["job-a: FAILED: boom"]"#
                } else {
                    "[]"
                },
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    serde_json::from_str(&format!(
        r#"{{"schema": 1, "run_id": "20261214T000000Z-probe-{id:06x}", "check": "probe",
            "commit": "{commit}", "runs": {runs}, "state": "{state}",
            "requested_unix_ms": {id}, "started_unix_ms": {id}, "finished_unix_ms": null,
            "supervisor_pid": null, "detail": null, "attempts": [{attempts}]}}"#
    ))
    .unwrap()
}

fn view(runs: &[Run], repeatable: bool) -> ReleaseGateView {
    let checks = parse_checks(
        format!(
            r#"{{"schema": 1, "checks": [{{"id": "probe", "name": {{"en": "Probe"}},
                "description": {{"en": "Probes."}}, "repeatable": {repeatable}}}]}}"#
        )
        .as_bytes(),
    )
    .unwrap();
    ReleaseGateView {
        canonical: Some(HEAD.to_owned()),
        home: PathBuf::from("/shared/release-checks"),
        checks: checks
            .iter()
            .map(|check| standing(check, runs, Some(HEAD)))
            .collect(),
        hardware: None,
    }
}

fn looping(runs: &[Run], status: LoopStatus) -> ReleaseGateView {
    let mut view = view(runs, true);
    view.checks = vec![standing_with_details(
        &view.checks[0].check,
        runs,
        Some(HEAD),
        CommitCounts::default(),
        status,
    )];
    view
}

fn pressed(
    panel: &ReleaseGatePanel,
    view: &ReleaseGateView,
    control: Option<ReleaseGateControl>,
    width: u32,
    height: u32,
) -> ReleaseGateLayout {
    release_gate_layout(
        panel,
        &ReleaseGateInput {
            view: Some(view),
            problem: None,
            control: &control
                .map(|control| ("probe".to_owned(), control))
                .into_iter()
                .collect(),
            stopping: &std::collections::BTreeSet::new(),
            language: "en",
        },
        240,
        width,
        height,
        40,
    )
}

fn layout(panel: &ReleaseGatePanel, view: &ReleaseGateView, height: u32) -> ReleaseGateLayout {
    pressed(panel, view, None, 1400, height)
}

fn card(view: &ReleaseGateView) -> ReleaseGateLayout {
    layout(&ReleaseGatePanel::default(), view, 900)
}

fn says(layout: &ReleaseGateLayout, text: &str) -> bool {
    layout.texts.iter().any(|shown| shown.text.contains(text))
}

fn label(layout: &ReleaseGateLayout, action: ReleaseGateAction) -> Option<&str> {
    layout
        .buttons
        .iter()
        .find(|(candidate, _, _)| *candidate == action)
        .map(|(_, _, label)| label.as_str())
}

#[test]
fn a_card_says_what_its_last_run_says_and_what_failed() {
    let view = view(&[run(2, "failed", HEAD, 1, 1)], false);
    let layout = layout(&ReleaseGatePanel::default(), &view, 900);
    assert_eq!(layout.cards.len(), 1);
    assert_eq!(layout.cards[0].colour, Colour::Red);
    assert!(layout
        .texts
        .iter()
        .any(|text| text.text == "What failed: job-a: FAILED: boom"
            && text.tone == ReleaseGateTone::Attention));
    // A check that runs once offers no count.
    assert!(!layout
        .buttons
        .iter()
        .any(|(action, _, _)| matches!(action, ReleaseGateAction::More(_))));
}

#[test]
fn a_running_check_offers_stop_and_says_which_of_its_runs_is_under_way() {
    let view = view(
        &[run(3, "running", HEAD, 3, 2), run(1, "passed", HEAD, 1, 1)],
        true,
    );
    let layout = layout(&ReleaseGatePanel::default(), &view, 900);
    assert_eq!(layout.cards[0].colour, Colour::Green);
    assert_eq!(layout.cards[0].disc, ReleaseGateDisc::Running);
    assert_eq!(
        layout.action_at(centre(&layout, ReleaseGateAction::Stop(0))),
        Some(ReleaseGateAction::Stop(0))
    );
    assert!(layout
        .texts
        .iter()
        .any(|text| text.text.ends_with("· run 2 of 3")));
}

#[test]
fn the_kept_runs_open_below_their_card_and_only_failures_offer_a_chat() {
    let runs = [
        run(3, "passed", HEAD, 1, 1),
        run(2, "failed", HEAD, 1, 1),
        run(1, "cancelled", HEAD, 1, 1),
    ];
    let view = view(&runs, false);
    let panel = ReleaseGatePanel {
        open_runs: Some("probe".to_owned()),
        ..ReleaseGatePanel::default()
    };
    let layout = layout(&panel, &view, 900);
    let asks = layout
        .buttons
        .iter()
        .filter_map(|(action, _, _)| match action {
            ReleaseGateAction::AskChat(index) => Some(*index),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(asks, [1]);
    assert_eq!(layout.run(1).unwrap().state, RunState::Failed);
}

#[test]
fn a_short_window_scrolls_the_page_block_by_block() {
    let runs = (1..=12)
        .map(|id| run(id, "passed", HEAD, 1, 1))
        .collect::<Vec<_>>();
    let view = view(&runs, false);
    let panel = ReleaseGatePanel {
        open_runs: Some("probe".to_owned()),
        ..ReleaseGatePanel::default()
    };
    let top = layout(&panel, &view, 400);
    assert!(top.max_scroll > 0);
    let scrolled = layout(
        &ReleaseGatePanel {
            scroll: top.max_scroll + 5,
            ..panel
        },
        &view,
        400,
    );
    assert!(scrolled.cards.is_empty());
    assert_eq!(
        scrolled.scrollbar.offset,
        i64::try_from(top.max_scroll).unwrap()
    );
}

fn centre(layout: &ReleaseGateLayout, action: ReleaseGateAction) -> (f64, f64) {
    let area = layout
        .buttons
        .iter()
        .find(|(candidate, _, _)| *candidate == action)
        .map(|(_, area, _)| *area)
        .unwrap();
    (
        f64::from(area.x + area.width / 2),
        f64::from(area.y + area.height / 2),
    )
}

#[test]
fn a_commit_that_passed_and_failed_turns_orange_and_keeps_its_failure_after_a_pass() {
    let view = view(
        &[
            run(4, "passed", HEAD, 1, 1),
            run(3, "failed", HEAD, 1, 1),
            run(2, "failed", HEAD, 1, 1),
            run(1, "passed", OLDER, 1, 1),
        ],
        false,
    );
    let layout = card(&view);
    assert_eq!(layout.cards[0].colour, Colour::Orange);
    assert!(says(
        &layout,
        "1 passed, 2 failed on canonical's newest commit · last run passed"
    ));
    assert!(layout.texts.iter().any(|text| {
        text.tone == ReleaseGateTone::Attention
            && text.text.starts_with("Last failure, ")
            && text.text.ends_with(": job-a: FAILED: boom")
    }));
    assert_eq!(
        label(&layout, ReleaseGateAction::AskFailures(0)),
        Some("Ask a chat about 2 failed runs")
    );
}

#[test]
fn each_colour_says_where_and_how_often_its_runs_ended_that_way() {
    for (runs, colour, status) in [
        (vec![], Colour::Grey, "Never finished a run"),
        (
            vec![run(2, "passed", HEAD, 1, 1), run(1, "passed", HEAD, 1, 1)],
            Colour::Green,
            "Passed 2 times on canonical's newest commit · last ",
        ),
        (
            vec![run(1, "passed", OLDER, 1, 1)],
            Colour::Yellow,
            "Passed on an older commit, bbbbbbbbbb · ",
        ),
        (
            vec![run(2, "failed", HEAD, 1, 1), run(1, "failed", HEAD, 1, 1)],
            Colour::Red,
            "Failed 2 times on canonical's newest commit · last ",
        ),
        (
            vec![run(1, "failed", OLDER, 1, 1)],
            Colour::Red,
            "Failed on bbbbbbbbbb · ",
        ),
    ] {
        let layout = card(&view(&runs, false));
        assert_eq!(layout.cards[0].colour, colour);
        assert!(says(&layout, status), "{status}: {:?}", layout.texts);
        assert_eq!(
            layout.cards[0].disc == ReleaseGateDisc::Never,
            colour == Colour::Grey
        );
    }
}

#[test]
fn every_card_colour_is_drawn_in_a_colour_of_its_own() {
    let drawn = [
        Colour::Grey,
        Colour::Green,
        Colour::Yellow,
        Colour::Orange,
        Colour::Red,
    ]
    .map(colour_of);
    for (index, one) in drawn.iter().enumerate() {
        assert!(!drawn[index + 1..].contains(one), "{one:?} is drawn twice");
    }
}

#[test]
fn the_strip_draws_each_run_by_its_outcome_and_underlines_the_newest_commit() {
    let mut mixed = run(3, "failed", HEAD, 2, 2);
    mixed.attempts[0].state = "passed".to_owned();
    let view = view(
        &[
            run(5, "running", HEAD, 1, 1),
            // A run that was stopped says nothing about the check.
            run(4, "cancelled", HEAD, 1, 1),
            mixed,
            run(2, "failed", OLDER, 1, 1),
            run(1, "passed", OLDER, 1, 1),
        ],
        true,
    );
    let layout = card(&view);
    assert_eq!(
        layout
            .marks
            .iter()
            .map(|mark| mark.kind)
            .collect::<Vec<_>>(),
        [
            ReleaseGateMarkKind::Passed,
            ReleaseGateMarkKind::Failed,
            ReleaseGateMarkKind::Mixed,
            ReleaseGateMarkKind::Running,
        ]
    );
    // One divider, between the two commits, and a line under the newest's
    // marks alone; the key beside the title draws the other line.
    let [divider] = layout.dividers[..] else {
        panic!("{:?}", layout.dividers);
    };
    assert!(layout.marks[1].area.x < divider.x && divider.x < layout.marks[2].area.x);
    let line = layout
        .newest
        .iter()
        .find(|line| line.y > layout.cards[0].area.y)
        .unwrap();
    assert_eq!(line.x, layout.marks[2].area.x);
    assert_eq!(
        line.x + line.width,
        layout.marks[3].area.x + layout.marks[3].area.width
    );
    assert_eq!(layout.strips[0].1, "Last 4 runs: 1 passed, 2 failed");

    let at = layout.marks[2].area;
    let hovered = layout
        .mark_at((f64::from(at.x + 1), f64::from(at.y + 1)))
        .unwrap();
    assert_eq!(
        layout.marks[hovered].detail,
        "failed on canonical's newest commit, aaaaaaaaaa\n1 of 2 failed\njob-a: FAILED: boom"
    );
}

#[test]
fn a_loop_says_what_it_does_next_and_its_switch_shows_where_it_stands() {
    let active = || run(9, "running", HEAD, 1, 1);
    let failed = || run(8, "failed", HEAD, 1, 1);
    let status = |enabled, phase| LoopStatus {
        enabled,
        phase,
        consecutive_failures: 2,
        next_run_unix_ms: Some(60_000),
        ..LoopStatus::default()
    };
    for (runs, status, now, main, disc, skips) in [
        (
            vec![active()],
            status(true, LoopPhase::Running),
            "Looping · running since ",
            (ReleaseGateAction::Stop(0), "Stop"),
            ReleaseGateDisc::Running,
            false,
        ),
        (
            vec![failed()],
            status(true, LoopPhase::Running),
            "Looping · the next run is starting",
            (ReleaseGateAction::Stop(0), "Stop"),
            ReleaseGateDisc::Running,
            false,
        ),
        (
            vec![active()],
            status(false, LoopPhase::StoppingAfterRun),
            " · the loop ends after this run",
            (ReleaseGateAction::Stop(0), "Stop"),
            ReleaseGateDisc::Running,
            false,
        ),
        (
            vec![failed()],
            status(true, LoopPhase::Backoff),
            " or on a new commit · 2 failures in a row",
            (ReleaseGateAction::Stop(0), "Stop"),
            ReleaseGateDisc::Waiting,
            true,
        ),
        (
            vec![failed()],
            status(false, LoopPhase::StoppingAfterRun),
            "The loop is ending",
            (ReleaseGateAction::Stop(0), "Stopping…"),
            ReleaseGateDisc::Standing,
            false,
        ),
    ] {
        let on = status.enabled;
        let layout = card(&looping(&runs, status));
        assert!(says(&layout, now), "{now}: {:?}", layout.texts);
        assert_eq!(label(&layout, main.0), Some(main.1), "{now}");
        assert_eq!(layout.cards[0].disc, disc, "{now}");
        assert_eq!(layout.switched_on(ReleaseGateAction::Loop(0)), Some(on));
        assert_eq!(
            label(&layout, ReleaseGateAction::RunNow(0)).is_some(),
            skips,
            "{now}"
        );
        // A loop runs the check once at a time, so it asks for no count.
        assert_eq!(label(&layout, ReleaseGateAction::More(0)), None);
    }
}

#[test]
fn a_press_shows_before_the_check_s_record_does() {
    let idle = view(&[run(1, "passed", HEAD, 1, 1)], false);
    let panel = ReleaseGatePanel::default();
    let shown = |view: &ReleaseGateView, control| pressed(&panel, view, control, 1400, 900);
    // A check that cannot repeat within one run still loops.
    assert_eq!(
        shown(&idle, None).switched_on(ReleaseGateAction::Loop(0)),
        Some(false)
    );
    let starting = shown(&idle, Some(ReleaseGateControl::LoopOn));
    assert_eq!(starting.switched_on(ReleaseGateAction::Loop(0)), Some(true));
    assert_eq!(
        label(&starting, ReleaseGateAction::Start(0)),
        Some("Starting…")
    );
    let waiting = looping(
        &[run(1, "failed", HEAD, 1, 1)],
        LoopStatus {
            enabled: true,
            phase: LoopPhase::Backoff,
            consecutive_failures: 1,
            next_run_unix_ms: Some(60_000),
            ..LoopStatus::default()
        },
    );
    let off = shown(&waiting, Some(ReleaseGateControl::LoopOff));
    assert_eq!(off.switched_on(ReleaseGateAction::Loop(0)), Some(false));
    assert_eq!(label(&off, ReleaseGateAction::RunNow(0)), None);
    let now = shown(&waiting, Some(ReleaseGateControl::RunNow));
    assert_eq!(label(&now, ReleaseGateAction::RunNow(0)), Some("Starting…"));
    let stop = shown(&waiting, Some(ReleaseGateControl::Stop));
    assert_eq!(stop.switched_on(ReleaseGateAction::Loop(0)), Some(false));
    assert_eq!(label(&stop, ReleaseGateAction::Stop(0)), Some("Stopping…"));
}

#[test]
fn a_check_that_stopped_on_its_own_says_why() {
    for (detail, said) in [
        (
            INTERRUPTED_DETAIL,
            "The check stopped unexpectedly, for example because the computer restarted.",
        ),
        ("no worktree", "The check stopped: no worktree"),
    ] {
        let layout = card(&looping(
            &[],
            LoopStatus {
                detail: Some(detail.to_owned()),
                ..LoopStatus::default()
            },
        ));
        assert!(says(&layout, said), "{:?}", layout.texts);
    }
}

/// What a card offers changes with every state a loop passes through; where
/// its Start, Loop and Runs stand, and how tall it is, does not.
#[test]
fn a_loop_s_changes_move_no_control() {
    let states = [
        card(&view(&[], true)),
        card(&view(&[run(1, "failed", HEAD, 1, 1)], false)),
        card(&looping(
            &[run(2, "running", HEAD, 1, 1), run(1, "failed", HEAD, 1, 1)],
            LoopStatus {
                enabled: true,
                phase: LoopPhase::Running,
                ..LoopStatus::default()
            },
        )),
    ];
    let placed = |layout: &ReleaseGateLayout| {
        let of = |wanted: fn(&ReleaseGateAction) -> bool| {
            layout
                .buttons
                .iter()
                .find(|(action, _, _)| wanted(action))
                .map(|(_, area, _)| *area)
                .unwrap()
        };
        (
            layout.cards[0].area,
            of(|action| {
                matches!(
                    action,
                    ReleaseGateAction::Start(_) | ReleaseGateAction::Stop(_)
                )
            }),
            of(|action| matches!(action, ReleaseGateAction::Loop(_))),
            of(|action| matches!(action, ReleaseGateAction::Runs(_))),
        )
    };
    assert_eq!(placed(&states[0]), placed(&states[1]));
    assert_eq!(placed(&states[0]), placed(&states[2]));
}

#[test]
fn a_narrow_card_gives_its_controls_a_row_without_overlapping_them() {
    let view = looping(
        &[run(1, "failed", HEAD, 1, 1), run(0, "failed", HEAD, 1, 1)],
        LoopStatus::default(),
    );
    let tall = card(&view).cards[0].area.height;
    for width in [1400, 1000, 760, crate::frontend::MINIMUM_WINDOW.0] {
        let layout = pressed(&ReleaseGatePanel::default(), &view, None, width, 900);
        assert_eq!(layout.cards[0].area.height > tall, width < 1400, "{width}");
        let card = layout.cards[0].area;
        for (index, (action, area, _)) in layout.buttons.iter().enumerate() {
            assert!(
                area.x >= card.x && area.x + area.width <= card.x + card.width,
                "{width}: {action:?} leaves its card"
            );
            for (other, beside, _) in &layout.buttons[index + 1..] {
                assert!(
                    area.x + area.width <= beside.x
                        || beside.x + beside.width <= area.x
                        || area.y + area.height <= beside.y
                        || beside.y + beside.height <= area.y,
                    "{width}: {action:?} overlaps {other:?}"
                );
            }
        }
    }
}

#[test]
fn the_kept_runs_say_which_looped_which_lost_files_and_which_commit_they_ran_on() {
    let mut looped = run(3, "failed", HEAD, 1, 1);
    looped.continuous = true;
    looped.artifacts_pruned = true;
    let mut several = run(2, "failed", HEAD, 3, 3);
    several.attempts[0].state = "passed".to_owned();
    let mut passed = run(1, "passed", OLDER, 1, 1);
    passed.artifacts_pruned = true;
    let view = view(&[looped, several, passed], true);
    let panel = ReleaseGatePanel {
        open_runs: Some("probe".to_owned()),
        ..ReleaseGatePanel::default()
    };
    let layout = layout(&panel, &view, 900);
    for text in [
        "Loop · only logs kept",
        "2 of 3 failed",
        "On canonical's newest commit",
        "On older commits",
        // The failure took the description's place on the card.
        "Probes.",
    ] {
        assert!(
            layout.texts.iter().any(|shown| shown.text == text),
            "{text}: {:?}",
            layout.texts
        );
    }
    let pruned = layout
        .texts
        .iter()
        .filter(|text| text.text.contains("only logs kept"));
    assert_eq!(pruned.count(), 1, "only a failure misses its files");
}

fn with_hardware(build: ObservedBuild) -> ReleaseGateView {
    let mut view = view(&[run(1, "passed", HEAD, 1, 1)], false);
    view.hardware = Some(HardwareEvidence::Observed(Box::new(build)));
    view
}

fn evidence_colours(layout: &ReleaseGateLayout) -> Vec<Colour> {
    layout.evidence.iter().map(|(_, colour)| *colour).collect()
}

/// What the page says in the failure colour.
fn alerts(layout: &ReleaseGateLayout) -> Vec<&str> {
    layout
        .texts
        .iter()
        .filter(|text| text.tone == ReleaseGateTone::Attention)
        .map(|text| text.text.as_str())
        .collect()
}

#[test]
fn hardware_evidence_stands_below_the_checks_and_changes_none_of_them() {
    let build = observed_hardware(HEAD, Freshness::Newest);
    let layout = card(&with_hardware(build));
    // Nothing recorded about X11 programs is grey, beside two areas that are proven.
    assert_eq!(
        evidence_colours(&layout),
        [Colour::Green, Colour::Grey, Colour::Green]
    );
    for said in [
        "Hardware evidence",
        "Newest version used here: aaaaaaaaaa · last recorded ",
        "This is canonical's newest commit.",
        "Screens: working",
        "DP-2 · 3840 × 2160 · 144 Hz · 139845 pictures of the renderer shown",
        "HDMI-A-1 · 1920 × 1080 · 60 Hz · 87293 pictures of the renderer shown",
        "12 pictures were drawn without the renderer on purpose",
        "X11 programs: no evidence yet",
        "Crashes: none recorded",
    ] {
        assert!(says(&layout, said), "{said}: {:?}", layout.texts);
    }
    assert_eq!(alerts(&layout), Vec::<&str>::new());

    // The section only tells: the card, its controls and its colour stay as without it.
    let plain = card(&view(&[run(1, "passed", HEAD, 1, 1)], false));
    assert_eq!(layout.cards, plain.cards);
    assert_eq!(layout.buttons, plain.buttons);
    let below = layout.cards[0].area.y + layout.cards[0].area.height;
    assert!(layout.evidence.iter().all(|(disc, _)| disc.y > below));
}

#[test]
fn a_build_behind_canonical_is_shown_and_never_green() {
    for (freshness, said, alert) in [
        (
            Freshness::Another {
                changed: vec!["one".to_owned(), "two".to_owned()],
            },
            "2 files of the code that drives the screens are different there.",
            true,
        ),
        (
            Freshness::Another {
                changed: Vec::new(),
            },
            "The code that drives the screens is the same in both.",
            false,
        ),
        (
            Freshness::Unknown,
            "This version could not be compared with canonical's newest commit.",
            true,
        ),
    ] {
        let layout = card(&with_hardware(observed_hardware(OLDER, freshness)));
        assert_eq!(
            evidence_colours(&layout),
            [Colour::Yellow, Colour::Grey, Colour::Yellow]
        );
        assert!(says(&layout, "Newest version used here: bbbbbbbbbb"));
        assert!(says(&layout, "Screens: worked on this version"));
        // A long line is broken between words, in one tone.
        let words = |tone: Option<ReleaseGateTone>| {
            layout
                .texts
                .iter()
                .filter(|text| tone.is_none_or(|tone| text.tone == tone))
                .map(|text| text.text.as_str())
                .collect::<Vec<_>>()
                .join(" ")
        };
        assert!(words(None).contains(said), "{said}: {:?}", layout.texts);
        assert_eq!(
            words(Some(ReleaseGateTone::Attention)).contains(said),
            alert,
            "{said}"
        );
    }
}

#[test]
fn a_hardware_problem_reaches_the_top_of_the_page_and_names_itself() {
    let mut build = observed_hardware(HEAD, Freshness::Newest);
    build.recorded_seconds = 10;
    build.renderers = vec![OLDER.to_owned()];
    build.screens.verdict = Verdict::Problem;
    build.screens.fallbacks = [
        (FallbackCause::WindowPicture, 1),
        (FallbackCause::Renderer, 3),
    ]
    .into_iter()
    .collect();
    build.screens.displays[0].missing_flips = true;
    build.screens.displays[0].flips = 0;
    build.screens.displays[0].drawn = 40;
    build.xwayland.verdict = Verdict::Problem;
    build.xwayland.implicit = 5;
    build.crashes.verdict = Verdict::Problem;
    build.crashes.broker = 2;
    let layout = card(&with_hardware(build));
    assert_eq!(evidence_colours(&layout), [Colour::Red; 3]);
    let alerts = alerts(&layout).join(" ");
    for said in [
        "The hardware evidence below the checks shows a problem.",
        "still runs from version bbbbbbbbbb.",
        "1 picture was not drawn by the renderer: it cannot read the picture of a window.",
        "3 pictures were not drawn by the renderer: it stopped, refused or did not run.",
        "the renderer drew 40 pictures, and none was shown",
        "5 pictures did not say when they were finished.",
        "SeedDesk crashed 2 times on this version.",
    ] {
        assert!(alerts.contains(said), "{said}: {alerts}");
    }
    // No check failed, so none of them looks as if it had.
    assert_eq!(layout.cards[0].colour, Colour::Green);
}

#[test]
fn missing_evidence_is_said_to_be_missing() {
    for (hardware, said) in [
        (None, "Reading the records of this computer…"),
        (Some(Absence::NothingRecorded), "Nothing is recorded yet."),
        (
            Some(Absence::Unreadable),
            "The records of this computer could not be read.",
        ),
        (
            Some(Absence::NoGraphicsCard),
            "The records come from a computer without a graphics card",
        ),
    ] {
        let mut view = view(&[], false);
        view.hardware = hardware.map(HardwareEvidence::Absent);
        let layout = card(&view);
        assert!(says(&layout, said), "{said}: {:?}", layout.texts);
        assert!(layout.evidence.is_empty());
        assert_eq!(alerts(&layout), Vec::<&str>::new());
    }
}

#[test]
fn a_short_window_scrolls_to_the_last_line_of_the_evidence() {
    let view = with_hardware(observed_hardware(HEAD, Freshness::Newest));
    let top = layout(&ReleaseGatePanel::default(), &view, 400);
    assert!(!says(&top, "Crashes: none recorded"));
    let panel = ReleaseGatePanel {
        scroll: top.max_scroll,
        ..ReleaseGatePanel::default()
    };
    assert!(says(&layout(&panel, &view, 400), "Crashes: none recorded"));
}
