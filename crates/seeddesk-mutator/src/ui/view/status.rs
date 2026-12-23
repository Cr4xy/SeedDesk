use super::panels_localization::{
    format as panel_format, plural as panel_plural, text as panel_text,
};
use super::*;
use crate::RunningDiagnosticWire;

/// Authoritative-gate lifecycle bubbles are Mutator notices with dedicated accents (running=violet,
/// success=green, failure=failure-family) so repo validation does not read like a network warning.
pub(crate) use seeddesk_mutator_paint::{
    canon_color, gate_running_accent_color, gate_warning_accent_color,
};
pub(super) fn render_notice(
    canvas: &mut Canvas<'_>,
    sidebar: i32,
    width: i32,
    font: &Font,
    notice: &str,
) {
    let theme = mutator_theme();
    let palette = &theme.palette().header;
    let content_left = sidebar;
    let content_width = width.saturating_sub(content_left);
    let lines = notice_lines(font, notice, sidebar, width);
    let height = notice_height_for_lines(lines.len());
    let header_bottom = header_height(sidebar, width as u32);
    fill_rect(
        canvas,
        content_left,
        header_bottom,
        content_width,
        height.saturating_sub(NOTICE_BOTTOM_GAP),
        theme.color(palette.notice),
    );
    let text_color = theme.color(palette.notice_text);
    let text_size = theme.text(theme.typography().transcript.notice);
    let line_height = theme.metric(theme.spacing().transcript.notice_line_height);
    for (row, line) in lines.iter().enumerate() {
        let baseline = header_bottom
            + NOTICE_VERTICAL_PADDING
            + text_size as i32
            + i32::try_from(row)
                .unwrap_or(i32::MAX)
                .saturating_mul(line_height);
        draw_text(
            canvas,
            font,
            content_left + NOTICE_HORIZONTAL_INSET,
            baseline,
            line,
            text_size,
            text_color,
        );
    }
}

/// Initial empty-chat layout measured once for both painting and hit-testing; prompts to set up a
/// provider in Settings -> Providers when none is enabled.
pub(crate) struct EmptyStateLayout {
    /// Each wrapped line, with its size, colour and baseline.
    lines: Vec<(String, f32, Color, i32)>,
    pub(crate) set_up_provider: Option<Area>,
}

pub(crate) fn empty_state_layout(
    font: &Font,
    sidebar: i32,
    width: i32,
    height: i32,
    content_top: i32,
    provider_enabled: bool,
) -> EmptyStateLayout {
    let theme = mutator_theme();
    let palette = &theme.palette().window;
    let typography = theme.typography();
    let content_left = sidebar;
    let content_width = width.saturating_sub(content_left);
    let center_x = content_left + content_width / 2;
    let center_y = content_top + (height - content_top) / 2;
    let mut baseline = center_y - 12;
    let title = (
        "No chat is open",
        theme.text(typography.window.empty_title),
        theme.color(palette.empty_title),
    );
    let hint = |key| {
        (
            key,
            theme.text(typography.window.empty_hint),
            theme.color(palette.empty_hint),
        )
    };
    let rows = if provider_enabled {
        vec![
            title,
            hint("Click (+) New Chat or press Enter to start one with Codex, Claude, Gemini, or all."),
            (
                "(+) New App opens the form for asking for a new SeedDesk app.",
                theme.text(typography.window.empty_note),
                theme.color(palette.empty_note),
            ),
        ]
    } else {
        vec![title, hint("empty.no_provider")]
    };
    let mut lines = Vec::new();
    for (key, size, color) in rows {
        for line in wrap_text(font, text(key), (content_width - 48).max(1), size) {
            lines.push((line, size, color, baseline));
            baseline += size.ceil() as i32 + seeddesk_ui::appearance::metric(6);
        }
        baseline += seeddesk_ui::appearance::metric(8);
    }
    let set_up_provider = (!provider_enabled).then(|| {
        let label = text_width(
            font,
            text("empty.set_up_provider"),
            theme.text(typography.settings.button),
        )
        .ceil() as i32;
        let button_width = (label + seeddesk_ui::appearance::metric(40))
            .max(seeddesk_ui::appearance::metric(150))
            .min(content_width.max(1));
        Area {
            x: center_x - button_width / 2,
            y: baseline,
            width: button_width,
            height: seeddesk_ui::appearance::metric(32),
        }
    });
    EmptyStateLayout {
        lines,
        set_up_provider,
    }
}

pub(crate) fn render_empty_state(
    canvas: &mut Canvas<'_>,
    sidebar: i32,
    width: i32,
    height: i32,
    font: &Font,
    content_top: i32,
    provider_enabled: bool,
) {
    let layout = empty_state_layout(font, sidebar, width, height, content_top, provider_enabled);
    let center_x = sidebar + width.saturating_sub(sidebar) / 2;
    for (line, size, color, baseline) in &layout.lines {
        draw_centered_text(canvas, font, center_x, *baseline, line, *size, *color);
    }
    if let Some(button) = layout.set_up_provider {
        let theme = mutator_theme();
        draw_skinned_button(
            canvas,
            font,
            button,
            &looks::settings::provider(),
            State::REST,
            button.y + seeddesk_ui::appearance::metric(22),
            text("empty.set_up_provider"),
            theme.text(theme.typography().settings.button),
            theme.color(theme.palette().settings.button_label),
        );
    }
}

/// Formats the chat status line; `voice` is the backend name for single-agent chats or the exact
/// model for mixed chats (where e.g. "Claude" alone is ambiguous).
pub(super) fn status_text(
    status: &ChatStatus,
    voice: &str,
    background_tasks: usize,
    live_subordinate_agents: usize,
) -> String {
    let args = [("voice", voice)];
    if live_subordinate_agents > 0 {
        return plural_message(
            "status.collaborators",
            live_subordinate_agents as u64,
            &[
                ("voice", voice),
                ("count", &live_subordinate_agents.to_string()),
            ],
        );
    }
    match status {
        ChatStatus::Connecting => format_message("status.connecting", &args),
        ChatStatus::Ready if background_tasks == 1 => {
            format_message("status.background.one", &args)
        }
        ChatStatus::Ready if background_tasks > 1 => plural_message(
            "status.background",
            background_tasks as u64,
            &[("voice", voice), ("count", &background_tasks.to_string())],
        ),
        ChatStatus::Ready => text("Ready").to_owned(),
        ChatStatus::Waiting => format_message("status.waiting", &args),
        ChatStatus::Streaming => format_message("status.responding", &args),
        ChatStatus::Stalled => format_message("status.stalled", &args),
        ChatStatus::TransportProblem(detail) => format!("{detail}; {}", text("Retrying…")),
        ChatStatus::UsageLimited => format_message("status.usage", &args),
        ChatStatus::CapacityLimited => format_message("status.capacity", &args),
        ChatStatus::TransientError => format_message("status.transient_error", &args),
        ChatStatus::CredentialLimited => format_message("status.credential", &args),
        ChatStatus::ModelAccessLimited => format_message("status.model_access", &args),
        ChatStatus::Failed(detail) => format!(
            "{}: {detail}",
            format_message("status.failed.heading", &[("voice", voice)])
        ),
    }
}

/// Formats a coarse glanceable age: worded sub-minute label under 1m, minutes under an hour, then
/// hours and minutes (deliberately omits seconds).
pub(crate) fn quiet_age_label(elapsed_ms: u64) -> String {
    let total_minutes = elapsed_ms / 60_000;
    let hours = total_minutes / 60;
    let minutes = total_minutes % 60;
    if hours > 0 {
        format_message(
            "duration.hours",
            &[
                ("hours", &hours.to_string()),
                ("minutes", &format!("{minutes:02}")),
            ],
        )
    } else if minutes > 0 {
        format_message("duration.minutes", &[("minutes", &minutes.to_string())])
    } else {
        text("under 1m").to_owned()
    }
}

/// Status once post-turn background tasks outlast their grace period: stops promising an answer and
/// reports neutral facts/age, since a backgrounded authoritative gate legitimately runs for hours
/// while idle.
pub(crate) fn overdue_background_tasks_status_text(
    voice: &str,
    quiet_since_unix_ms: u64,
    now_unix_ms: u64,
    background_tasks: usize,
) -> String {
    let age = quiet_age_label(now_unix_ms.saturating_sub(quiet_since_unix_ms));
    plural_message(
        "status.overdue",
        background_tasks as u64,
        &[
            ("voice", voice),
            ("age", &age),
            ("count", &background_tasks.to_string()),
        ],
    )
}

/// Status for a guardian-private out-of-process chat: still controlled by this window, so it
/// renders like local status rather than attributing work to another window.
pub(crate) fn hosted_chat_status_text(
    agent: ChatAgent,
    status: &ChatStatus,
    voice: &str,
    background_tasks: usize,
    live_subordinate_agents: usize,
) -> String {
    if agent == ChatAgent::Mixed
        && matches!(status, ChatStatus::Ready)
        && background_tasks == 0
        && live_subordinate_agents == 0
    {
        text("Ready · hand a model the turn").to_owned()
    } else {
        status_text(status, voice, background_tasks, live_subordinate_agents)
    }
}

/// Status while a brokered build runs: `authoritative` must come from attempt authorization (never
/// gate output), so unclassified or diagnostic VM builds read as "build"; parenthesized progress,
/// pending-job-history ETA, this gate's failures, and turn failed gates appear when published.
pub(crate) fn authoritative_gate_status_text(
    elapsed: Duration,
    authoritative: bool,
    jobs: Option<&GateJobCounts>,
    eta: Option<GateEta>,
    failures: Option<u32>,
    check_failures: Option<u32>,
) -> String {
    let mode = running_gate_label(
        jobs,
        eta.map(GateEstimate::Finish),
        failures,
        check_failures,
    );
    running_gate_status_text(elapsed, authoritative, mode)
}

/// A code update replaces the plan within this attempt. Its forecast is
/// required work, not a reset of jobs claimed to have passed in that plan.
pub(crate) fn updating_gate_status_text(
    elapsed: Duration,
    authoritative: bool,
    jobs: Option<&GateJobCounts>,
    eta: Option<GateEta>,
    failures: Option<u32>,
) -> String {
    let mut parts = vec![panel_text("gate.updating").to_owned()];
    if let Some(jobs) = jobs {
        parts.push(panel_plural(
            "gate.jobs_required",
            u64::from(jobs.to_run()),
            &[("count", &jobs.to_run().to_string())],
        ));
        if jobs.proven > 0 {
            parts.push(panel_format(
                "p1410",
                &[("value0", &jobs.proven.to_string())],
            ));
        }
    }
    let estimate = eta.map_or_else(
        || GateEstimate::Estimating(crate::GateWhereabouts::default()),
        GateEstimate::Finish,
    );
    if let Some(detail) = running_gate_label(None, Some(estimate), failures, None) {
        parts.push(detail);
    }
    running_gate_status_text(elapsed, authoritative, Some(parts.join(", ")))
}

fn running_gate_status_text(
    elapsed: Duration,
    authoritative: bool,
    mode: Option<String>,
) -> String {
    let elapsed = gate_elapsed_label(elapsed);
    let key = match (authoritative, mode.is_some()) {
        (true, true) => "gate.auth.running.detail",
        (true, false) => "gate.auth.running",
        (false, true) => "gate.build.running.detail",
        (false, false) => "gate.build.running",
    };
    match mode {
        Some(mode) => format_message(key, &[("mode", &mode), ("elapsed", &elapsed)]),
        None => format_message(key, &[("elapsed", &elapsed)]),
    }
}

/// Queued-gate header status: all checkouts gate on one host, so queued gates show queued status
/// (not running) with no ETA or job count since nothing has begun, while still tracking total
/// attempt elapsed time.
pub(crate) fn queued_gate_status_text(
    elapsed: Duration,
    authoritative: bool,
    failures: Option<u32>,
) -> String {
    let elapsed = gate_elapsed_label(elapsed);
    let mode = running_gate_label(None, None, failures, None);
    let key = match (authoritative, mode.is_some()) {
        (true, true) => "gate.auth.queued.detail",
        (true, false) => "gate.auth.queued",
        (false, true) => "gate.build.queued.detail",
        (false, false) => "gate.build.queued",
    };
    match mode {
        Some(mode) => format_message(key, &[("mode", &mode), ("elapsed", &elapsed)]),
        None => format_message(key, &[("elapsed", &elapsed)]),
    }
}

/// Diagnostic status line: names the diagnostic itself (never "build") and omits turn gate-failure
/// counts so they are not misread as diagnostic failures; job progress and ETA appear only when
/// published and non-queued.
pub(crate) fn diagnostic_status_text(
    elapsed: Duration,
    diagnostic: RunningDiagnosticWire,
    queued: bool,
    jobs: Option<&GateJobCounts>,
    eta: Option<GateEta>,
) -> String {
    let kind = text(match diagnostic {
        RunningDiagnosticWire::FocusedCommand => "gate.kind.focused_command",
        RunningDiagnosticWire::FocusedVmTest => "gate.kind.focused_vm_test",
        RunningDiagnosticWire::VmLabBuild => "gate.kind.vm_lab_build",
        RunningDiagnosticWire::FullRepository => "gate.kind.full_repository",
        RunningDiagnosticWire::FreshInstall => "gate.kind.fresh_install",
        RunningDiagnosticWire::PreviewBuild => "gate.kind.preview_build",
    });
    let elapsed = gate_elapsed_label(elapsed);
    let mode = (!queued)
        .then(|| running_gate_label(jobs, eta.map(GateEstimate::Finish), None, None))
        .flatten();
    let key = match (queued, mode.is_some()) {
        (false, true) => "gate.diagnostic.running.detail",
        (false, false) => "gate.diagnostic.running",
        (true, _) => "gate.diagnostic.queued",
    };
    match mode {
        Some(mode) => format_message(
            key,
            &[("kind", kind), ("mode", &mode), ("elapsed", &elapsed)],
        ),
        None => format_message(key, &[("kind", kind), ("elapsed", &elapsed)]),
    }
}

/// Formats gate duration in completed seconds, deliberately truncating subsecond fractions for
/// stable, consistent display across live status and finished lifecycle bubbles.
pub(crate) use seeddesk_mutator_locale::navigation::gate_elapsed_label;

/// Accent colour shared with gate warnings when Flake Gate still owes tests and nothing is running
/// (in-progress runs use running violet instead).
pub(crate) fn flake_gate_required_color() -> Color {
    gate_warning_accent_color()
}

/// Flake Gate status line: puts test name and run count first so right-side truncation in narrow
/// headers drops ETA/elapsed first (opposite of authoritative gate), uses Flake Gate's
/// recorded-duration ETA against `now_unix_ms`, and deliberately omits machine profile (shown in
/// panel).
pub(crate) fn flake_gate_status_text(
    elapsed: Duration,
    run: &FlakeGateRunWire,
    name: Option<&str>,
    required: u32,
    now_unix_ms: u64,
) -> String {
    let elapsed = gate_elapsed_label(elapsed);
    let remaining = run.tests_total.saturating_sub(run.tests_done);
    if run.queued {
        return plural_message(
            "flake.queued",
            u64::from(remaining),
            &[("elapsed", &elapsed), ("count", &remaining.to_string())],
        );
    }
    let mut facts = vec![match name {
        Some(name) => format!("{} · {name}", text("Flake Gate")),
        None => text("Flake Gate").to_owned(),
    }];
    if let Some(repetition) = run.repetition {
        facts.push(format_message(
            "flake.run",
            &[
                ("repetition", &repetition.to_string()),
                ("required", &required.to_string()),
            ],
        ));
    }
    if run.tests_total > 0 {
        let position = run.tests_done.saturating_add(1).min(run.tests_total);
        facts.push(format_message(
            "flake.position",
            &[
                ("position", &position.to_string()),
                ("total", &run.tests_total.to_string()),
            ],
        ));
    }
    if run.failures > 0 {
        facts.push(plural_message(
            "flake.failed",
            u64::from(run.failures),
            &[("count", &run.failures.to_string())],
        ));
    }
    if let Some(eta) = run.finish_unix_ms.and_then(|finish_unix_ms| {
        GateEta {
            finish_unix_ms,
            now_unix_ms,
        }
        .label()
    }) {
        facts.push(eta);
    }
    format_message(
        "flake.running",
        &[("progress", &facts.join(" · ")), ("elapsed", &elapsed)],
    )
}

/// Status when Flake Gate tests are owed and idle: must name the state rather than instructing the
/// user, since only the agent has the command to run it.
pub(crate) fn flake_gate_required_status_text(remaining: usize) -> String {
    plural_message(
        "flake.required",
        remaining as u64,
        &[("count", &remaining.to_string())],
    )
}

pub(crate) fn status_color(
    status: &ChatStatus,
    background_tasks: usize,
    live_subordinate_agents: usize,
) -> Color {
    let theme = mutator_theme();
    let palette = &theme.palette().status;
    if live_subordinate_agents > 0 {
        return theme.color(palette.running);
    }
    theme.color(match status {
        // A completed turn with background tasks still running is work in
        // progress, not readiness: the ready green appears only once the
        // agent is fully done with everything it has queued.
        ChatStatus::Ready if background_tasks > 0 => palette.running,
        ChatStatus::Ready => palette.ready,
        ChatStatus::Failed(_) => palette.failed,
        ChatStatus::Stalled
        | ChatStatus::TransportProblem(_)
        | ChatStatus::UsageLimited
        | ChatStatus::CapacityLimited
        | ChatStatus::TransientError
        | ChatStatus::ModelAccessLimited
        | ChatStatus::CredentialLimited => palette.held_up,
        ChatStatus::Connecting | ChatStatus::Waiting | ChatStatus::Streaming => palette.running,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A diagnostic is called what it is, never a build or a gate, and says
    /// nothing about how many gates have failed.
    #[test]
    fn a_running_diagnostic_is_named_by_its_kind() {
        let elapsed = Duration::from_secs(1_286);
        for (diagnostic, running) in [
            (
                RunningDiagnosticWire::FreshInstall,
                "Fresh-install test running for 21m 26s",
            ),
            (
                RunningDiagnosticWire::FocusedCommand,
                "Focused command running for 21m 26s",
            ),
            (
                RunningDiagnosticWire::FocusedVmTest,
                "Focused VM test running for 21m 26s",
            ),
            (
                RunningDiagnosticWire::VmLabBuild,
                "VM lab build running for 21m 26s",
            ),
            (
                RunningDiagnosticWire::FullRepository,
                "Full Repository run running for 21m 26s",
            ),
            (
                RunningDiagnosticWire::PreviewBuild,
                "Preview build running for 21m 26s",
            ),
        ] {
            assert_eq!(
                diagnostic_status_text(elapsed, diagnostic, false, None, None),
                running
            );
        }
        let jobs = GateJobCounts {
            pending: 1,
            running: 1,
            passed: 2,
            proven: 0,
            failed: 0,
        };
        assert_eq!(
            diagnostic_status_text(
                elapsed,
                RunningDiagnosticWire::FocusedVmTest,
                false,
                Some(&jobs),
                None,
            ),
            "Focused VM test (2 of 4 jobs passed, 1 running) running for 21m 26s",
            "progress the host published still stands beside the name"
        );
        assert_eq!(
            diagnostic_status_text(
                Duration::from_secs(9),
                RunningDiagnosticWire::FreshInstall,
                true,
                Some(&jobs),
                None,
            ),
            "Fresh-install test queued for 9s",
            "a queued run has begun nothing to count"
        );
    }

    #[test]
    fn an_update_names_the_replacement_work_and_its_forecast() {
        let jobs = GateJobCounts {
            pending: 44,
            proven: 7,
            ..GateJobCounts::default()
        };
        let eta = GateEta {
            finish_unix_ms: 1_000_000,
            now_unix_ms: 900_000,
        };
        let label = updating_gate_status_text(
            Duration::from_secs(450),
            true,
            Some(&jobs),
            Some(eta),
            Some(0),
        );
        assert_eq!(label, format!(
            "Authoritative gate (Updating to newer code, 44 jobs required, 7 proven earlier, {}, failed 0 times) running for 7m 30s",
            eta.label().unwrap()
        ));
        assert_eq!(
            updating_gate_status_text(Duration::from_secs(450), true, None, None, Some(0)),
            "Authoritative gate (Updating to newer code, Estimating…, failed 0 times) running for 7m 30s"
        );
    }
    use crate::tests_prelude::*;

    fn flake_run(check: Option<&str>, repetition: Option<u32>) -> FlakeGateRunWire {
        FlakeGateRunWire {
            elapsed_millis: 0,
            queued: false,
            check: check.map(str::to_owned),
            repetition,
            profile: Some("narrow-paced".to_owned()),
            tests_done: 1,
            tests_total: 7,
            failures: 0,
            finish_unix_ms: None,
        }
    }

    #[test]
    fn a_running_flake_gate_names_the_test_and_the_run_before_the_clock() {
        assert_eq!(
            flake_gate_status_text(
                Duration::from_secs(2_472),
                &flake_run(Some("root:focus_follows_keyboard"), Some(3)),
                Some("focus_follows_keyboard"),
                5,
                0,
            ),
            "Flake Gate · focus_follows_keyboard · run 3 of 5 · test 2 of 7 · \
running for 41m 12s",
            "a squeezed header must lose the clock before it loses the test"
        );
    }

    #[test]
    fn a_flake_gate_that_has_already_lost_a_test_does_not_read_as_one_going_well() {
        let mut run = flake_run(Some("root:focus_follows_keyboard"), Some(2));
        run.failures = 1;
        assert_eq!(
            flake_gate_status_text(
                Duration::from_secs(9),
                &run,
                Some("focus_follows_keyboard"),
                5,
                0,
            ),
            "Flake Gate · focus_follows_keyboard · run 2 of 5 · test 2 of 7 · \
1 test already failed · running for 9s"
        );
    }

    #[test]
    fn a_running_flake_gate_names_the_finish_its_runs_estimate() {
        let now_unix_ms = 1_725_000_000_000;
        let finish = now_unix_ms + 600_000;
        let mut run = flake_run(Some("root:focus_follows_keyboard"), Some(3));
        run.failures = 1;
        run.finish_unix_ms = Some(finish);
        assert_eq!(
            flake_gate_status_text(
                Duration::from_secs(9),
                &run,
                Some("focus_follows_keyboard"),
                5,
                now_unix_ms,
            ),
            format!(
                "Flake Gate · focus_follows_keyboard · run 3 of 5 · test 2 of 7 · \
1 test already failed · ETA: {} · running for 9s",
                clock_of(finish)
            )
        );
        assert_eq!(
            flake_gate_status_text(
                Duration::from_secs(700),
                &run,
                Some("focus_follows_keyboard"),
                5,
                finish + 100_000,
            ),
            format!(
                "Flake Gate · focus_follows_keyboard · run 3 of 5 · test 2 of 7 · \
1 test already failed · ETA: past {} · running for 11m 40s",
                clock_of(finish)
            ),
            "a clock time already gone by must not be presented as an arrival"
        );
        run.queued = true;
        assert_eq!(
            flake_gate_status_text(Duration::from_secs(200), &run, None, 5, now_unix_ms),
            "Flake Gate queued for 3m 20s · 6 tests to repeat",
            "a Flake Gate waiting for the pool has begun nothing to estimate"
        );
    }

    #[test]
    fn a_queued_flake_gate_counts_the_wait_rather_than_a_run_that_has_not_begun() {
        let mut run = flake_run(None, None);
        run.queued = true;
        assert_eq!(
            flake_gate_status_text(Duration::from_secs(200), &run, None, 5, 0),
            "Flake Gate queued for 3m 20s · 6 tests to repeat"
        );
    }

    #[test]
    fn a_run_whose_test_this_window_cannot_name_still_says_one_is_going_on() {
        assert_eq!(
            flake_gate_status_text(Duration::from_secs(9), &flake_run(None, None), None, 5, 0),
            "Flake Gate · test 2 of 7 · running for 9s"
        );
    }

    #[test]
    fn a_revision_that_owes_the_flake_gate_says_how_much_it_owes() {
        assert_eq!(
            flake_gate_required_status_text(1),
            "Flake Gate required · 1 test still to repeat"
        );
        assert_eq!(
            flake_gate_required_status_text(3),
            "Flake Gate required · 3 tests still to repeat"
        );
    }

    #[test]
    fn a_completed_turn_with_background_tasks_is_presented_as_busy() {
        assert_eq!(
            status_color(&ChatStatus::Ready, 0, 0),
            themed(|palette| palette.status.ready)
        );
        assert_eq!(
            status_color(&ChatStatus::Ready, 1, 0),
            themed(|palette| palette.status.running)
        );
        assert_eq!(
            status_color(&ChatStatus::Failed("gone".to_owned()), 2, 0),
            themed(|palette| palette.status.failed),
            "a stale task count must not repaint a dead chat as busy"
        );
        assert_eq!(
            status_text(&ChatStatus::Ready, Backend::Claude.label(), 0, 0),
            "Ready"
        );
        assert_eq!(
            status_text(&ChatStatus::Ready, Backend::Claude.label(), 1, 0),
            "Claude is running a background task…"
        );
        assert_eq!(
            status_text(&ChatStatus::Ready, Backend::Claude.label(), 3, 0),
            "Claude is running 3 background tasks…"
        );
        assert!(
            agent_is_working(&ChatStatus::Ready, 1, 0),
            "a background task still owes this chat an answer"
        );
    }

    #[test]
    fn a_completed_root_turn_with_live_collaboration_agents_stays_visibly_working() {
        assert_eq!(
            status_text(&ChatStatus::Ready, Backend::Codex.label(), 0, 2),
            "Codex has 2 collaboration agents working…"
        );
        assert_eq!(
            status_color(&ChatStatus::Ready, 0, 2),
            themed(|palette| palette.status.running)
        );
        assert!(agent_is_working(&ChatStatus::Ready, 0, 2));
        assert!(
            agent_is_working(&ChatStatus::Stalled, 0, 1),
            "root silence cannot age exact subordinate activity out"
        );
        assert_eq!(
            hosted_chat_status_text(ChatAgent::Mixed, &ChatStatus::Ready, "Codex", 0, 1),
            "Codex has 1 collaboration agent working…",
            "a mixed chat cannot invite a handover over a live subordinate"
        );
    }

    #[test]
    fn overdue_background_tasks_replace_the_running_promise_with_a_report() {
        assert_eq!(
            overdue_background_tasks_status_text(Backend::Claude.label(), 0, 25 * 60_000, 1),
            "Claude's answer ended 25m ago; 1 background task is still running"
        );
        assert_eq!(
            overdue_background_tasks_status_text(Backend::Codex.label(), 0, 65 * 60_000, 4),
            "Codex's answer ended 1h 05m ago; 4 background tasks are still running"
        );
        assert_eq!(quiet_age_label(30_000), "under 1m");
        assert_eq!(quiet_age_label(3 * 60 * 60_000), "3h 00m");
    }

    #[test]
    fn a_usage_limited_chat_says_it_will_continue_without_claiming_work_is_moving() {
        assert_eq!(
            status_text(&ChatStatus::UsageLimited, Backend::Claude.label(), 0, 0),
            "Claude usage is exhausted; continuing automatically after it resets"
        );
        assert!(!agent_is_working(&ChatStatus::UsageLimited, 0, 0));
        assert_eq!(
            chat_status_from_wire(&chat_status_wire(&ChatStatus::UsageLimited)),
            ChatStatus::UsageLimited
        );
    }

    #[test]
    fn a_chat_waiting_out_a_busy_provider_says_so_rather_than_blaming_the_account() {
        assert_eq!(
            status_text(&ChatStatus::CapacityLimited, Backend::Codex.label(), 0, 0),
            "Codex is at capacity; trying again automatically",
            "nothing the person owns is spent, so nothing may say it is"
        );
        assert!(!agent_is_working(&ChatStatus::CapacityLimited, 0, 0));
        assert_eq!(
            status_color(&ChatStatus::CapacityLimited, 0, 0),
            status_color(&ChatStatus::UsageLimited, 0, 0),
            "both automatic waits are the same kind of held-up chat to look at"
        );
        assert_eq!(
            chat_status_from_wire(&chat_status_wire(&ChatStatus::CapacityLimited)),
            ChatStatus::CapacityLimited
        );
    }

    #[test]
    fn a_chat_waiting_after_a_transient_provider_error_says_so_clearly() {
        assert_eq!(
            status_text(&ChatStatus::TransientError, Backend::Gemini.label(), 0, 0),
            "Gemini hit a temporary network or server error; trying again automatically",
            "neither the account's meter nor model capacity may be blamed for a network glitch"
        );
        let german = seeddesk_locale::Preferences {
            language: seeddesk_locale::Language::German,
            ..seeddesk_locale::Preferences::default()
        };
        seeddesk_locale::presentation::with_preferences(&german, || {
            assert_eq!(
                status_text(&ChatStatus::TransientError, Backend::Gemini.label(), 0, 0),
                "Bei Gemini gab es einen vorübergehenden Verbindungs- oder Serverfehler; ein neuer Versuch erfolgt automatisch"
            );
        });
        assert!(agent_is_running_for_state(
            &ChatStatus::TransientError,
            0,
            0
        ));
        assert!(!agent_is_working(&ChatStatus::TransientError, 0, 0));
        assert_eq!(
            status_color(&ChatStatus::TransientError, 0, 0),
            status_color(&ChatStatus::UsageLimited, 0, 0),
            "every automatic wait is the same kind of held-up chat to look at"
        );
        assert_eq!(
            chat_status_from_wire(&chat_status_wire(&ChatStatus::TransientError)),
            ChatStatus::TransientError
        );
    }

    #[test]
    fn a_chat_held_by_a_broken_login_says_what_it_waits_for() {
        assert_eq!(
            status_text(
                &ChatStatus::CredentialLimited,
                Backend::Claude.label(),
                0,
                0
            ),
            "Claude's login stopped working; continuing automatically once it is renewed",
            "neither the account's meter nor a busy provider may be blamed for a login"
        );
        assert!(!agent_is_working(&ChatStatus::CredentialLimited, 0, 0));
        assert_eq!(
            status_color(&ChatStatus::CredentialLimited, 0, 0),
            status_color(&ChatStatus::UsageLimited, 0, 0),
            "every automatic wait is the same kind of held-up chat to look at"
        );
        assert_eq!(
            chat_status_from_wire(&chat_status_wire(&ChatStatus::CredentialLimited)),
            ChatStatus::CredentialLimited
        );
    }

    #[test]
    fn guardian_private_chat_status_never_claims_another_window_owns_it() {
        assert_eq!(
            hosted_chat_status_text(
                ChatAgent::chosen(AgentModel::ClaudeOpus),
                &ChatStatus::Streaming,
                "Claude",
                0,
                0,
            ),
            "Claude is responding…"
        );
        assert_eq!(
            hosted_chat_status_text(ChatAgent::Mixed, &ChatStatus::Ready, "no model", 0, 0),
            "Ready · hand a model the turn"
        );
        assert_eq!(
            hosted_chat_status_text(ChatAgent::Mixed, &ChatStatus::Ready, "Codex", 2, 0),
            "Codex is running 2 background tasks…"
        );
    }

    #[test]
    fn the_thinking_indicator_stands_for_work_that_is_going_well() {
        assert!(agent_is_working(&ChatStatus::Waiting, 0, 0));
        assert!(agent_is_working(&ChatStatus::Streaming, 0, 0));
        assert!(
            !agent_is_working(&ChatStatus::Ready, 0, 0),
            "a finished turn owes nothing"
        );
        assert!(
            !agent_is_working(&ChatStatus::Connecting, 0, 0),
            "an agent that has not started a turn is not composing an answer"
        );
        for stopped in [
            ChatStatus::Stalled,
            ChatStatus::TransportProblem("connection reset".to_owned()),
            ChatStatus::Failed("gone".to_owned()),
        ] {
            assert!(
                !agent_is_working(&stopped, 2, 0),
                "{stopped:?} explains itself in the conversation; hopping dots beside that \
                 notice would promise progress nobody observed"
            );
        }
    }

    /// Verifies broker start/end lifecycle notices are persisted in order using the
    /// backward-readable notice shape with outcome, gate, and monotonic duration, while staying
    /// invisible to providers.
    #[test]
    fn authoritative_gate_lifecycle_bubbles_are_durable_and_provider_invisible() {
        let (_temporary, host, chat) = test_hosted_single_chat(842);
        let log_path = host
            .session
            .ownership
            .store
            .log_path(&host.session.workspace.identity);
        let mut runtime = test_chat_host_runtime(
            host,
            chat,
            "11111111-2222-4333-8444-555555555555",
            "0123456789abcdef0123456789abcdef",
            "i-52-09abcdef.sock",
        );
        let build_state = Arc::clone(&runtime.host.session.build_broker.build_state);
        let active_builds = Arc::clone(&runtime.host.session.build_broker.active_builds);

        let mut succeeded = ActiveBrokerBuild::begin(&build_state, &active_builds).unwrap();
        succeeded.started_at = seeddesk_core::clock::behaviour()
            .checked_sub(Duration::from_secs(65))
            .unwrap();
        succeeded.bind_preview(PreviewScope::Bundle).unwrap();
        assert!(runtime.poll_gate_lifecycle());
        succeeded.note_jobs(Some(GateJobCounts {
            pending: 0,
            running: 0,
            passed: 7,
            proven: 3,
            failed: 0,
        }));
        succeeded.note_succeeded();
        drop(succeeded);
        assert!(runtime.poll_gate_lifecycle());

        let failed = ActiveBrokerBuild::begin(&build_state, &active_builds).unwrap();
        failed
            .bind_preview(PreviewScope::registry(["notepad".to_owned()]).unwrap())
            .unwrap();
        assert!(runtime.poll_gate_lifecycle());
        drop(failed);
        assert!(runtime.poll_gate_lifecycle());

        assert_eq!(runtime.core.messages.len(), 4);
        let kinds = runtime
            .core
            .messages
            .iter()
            .map(gate_bubble_kind)
            .collect::<Vec<_>>();
        assert_eq!(
            kinds,
            vec![
                Some(GateBubbleKind::Started),
                Some(GateBubbleKind::Succeeded),
                Some(GateBubbleKind::Started),
                Some(GateBubbleKind::Failed),
            ]
        );
        assert_eq!(
            runtime.core.messages[0].text,
            "The authoritative gate started."
        );
        assert!(runtime.core.messages[1].text.contains("succeeded in 1m "));
        assert!(runtime.core.messages[1]
            .text
            .contains("**Jobs:** 7 of 7 jobs passed, 3 jobs had already passed in earlier gates"));
        assert!(runtime.core.messages[3]
            .text
            .contains("did not succeed after"));
        assert!(
            !runtime.core.messages[3].text.contains("**Jobs:**"),
            "a gate that published no count of its jobs is named by its outcome alone"
        );

        let diagnostic_build = ActiveBrokerBuild::begin(&build_state, &active_builds).unwrap();
        drop(diagnostic_build);
        assert!(
            !runtime.poll_gate_lifecycle(),
            "a diagnostic VM build has no authoritative gate bubbles"
        );

        let attempt = |message: &ChatMessage| {
            message
                .item_id
                .as_deref()
                .unwrap()
                .strip_prefix(AUTHORITATIVE_GATE_NOTICE_PREFIX)
                .unwrap()
                .split_once(':')
                .unwrap()
                .0
                .to_owned()
        };
        assert_eq!(
            attempt(&runtime.core.messages[0]),
            attempt(&runtime.core.messages[1]),
            "one gate's start and result retain one display identity"
        );
        assert_ne!(
            attempt(&runtime.core.messages[1]),
            attempt(&runtime.core.messages[2]),
            "a later gate cannot update or impersonate the earlier pair"
        );
        assert!(runtime
            .core
            .messages
            .iter()
            .all(|message| message.speaker == Speaker::System));
        assert_eq!(
            GateBubbleKind::Started.palette(),
            (gate_running_bubble_color(), gate_running_accent_color())
        );
        assert_eq!(GateBubbleKind::Succeeded.palette().1, canon_color());
        assert_eq!(GateBubbleKind::Failed.palette().1, failure_accent_color());

        let duplicate = duplicate_continuation_prompt(&runtime.core.messages, "Continue.").unwrap();
        let handover = mixed_handover_prompt(&runtime.core.messages, 0, AgentModel::CodexSol, 0);
        for provider_input in [duplicate, handover] {
            assert!(
                !provider_input.contains("authoritative gate")
                    && !provider_input.contains("**Jobs:**"),
                "a UI-only gate bubble reached provider input: {provider_input}"
            );
        }

        let restored = open_chat_log(&log_path).unwrap().unwrap();
        assert_eq!(restored.messages, runtime.core.messages);
        let records = fs::read_to_string(log_path).unwrap();
        for line in records.lines().skip(1) {
            assert_eq!(
                serde_json::from_str::<Value>(line).unwrap()["kind"],
                "notice",
                "lifecycle bubbles keep the transcript kind older Mutators already read"
            );
        }
        assert!(build_state.lock().unwrap().gate_lifecycle.is_empty());
    }

    /// Guards against reading another attempt's `SDScheduler` failure record or showing zero
    /// failures; only the running attempt's exact matching record is displayed.
    #[test]
    fn a_running_gates_own_failures_are_read_from_its_exact_attempt_record() {
        let (_temporary, host, chat) = test_hosted_single_chat(842);
        let runtime = test_chat_host_runtime(
            host,
            chat,
            "11111111-2222-4333-8444-555555555556",
            "0123456789abcdef0123456789abcdee",
            "i-52-09abcdee.sock",
        );
        let build_state = Arc::clone(&runtime.host.session.build_broker.build_state);
        let active_builds = Arc::clone(&runtime.host.session.build_broker.active_builds);
        let running = ActiveBrokerBuild::begin(&build_state, &active_builds).unwrap();
        running.bind_preview(PreviewScope::Bundle).unwrap();
        let attempt = runtime
            .host
            .session
            .build_broker
            .active_gate()
            .expect("a gate is running")
            .attempt_id;
        assert_eq!(
            runtime.snapshot(None).build_attempt_id.as_deref(),
            Some(attempt.as_str())
        );

        let failures_shown = |records: serde_json::Value| {
            let status: seeddesk_workflow::sdscheduler_ipc::OverallStatus =
                serde_json::from_value(serde_json::json!({ "attempts": records })).unwrap();
            seeddesk_workflow::live_gate::observe_in(&status, &attempt)
                .and_then(|live| live.failed_checks)
        };
        assert_eq!(
            failures_shown(serde_json::json!([
                {"attempt_id": "someoneelsesattempt", "failed_checks": 4},
            ])),
            None,
            "another attempt's record says nothing about this one"
        );
        assert_eq!(
            failures_shown(serde_json::json!([{"attempt_id": attempt, "failed_checks": 0}])),
            None,
            "a gate that has failed nothing has nothing to contradict"
        );
        assert_eq!(
            failures_shown(serde_json::json!([{"attempt_id": attempt, "failed_checks": 2}])),
            Some(2)
        );
        drop(running);
    }

    /// Cross-attempt failure counter resets only on an accepted user message so repeated gate
    /// failures expose an agent loop making no progress.
    #[test]
    fn a_chats_gate_failures_are_counted_until_its_next_message() {
        let (_temporary, host, chat) = test_hosted_single_chat(841);
        let runtime = test_chat_host_runtime(
            host,
            chat,
            "11111111-2222-4333-8444-555555555555",
            "0123456789abcdef0123456789abcdef",
            "i-51-09abcdef.sock",
        );
        let build_state = Arc::clone(&runtime.host.session.build_broker.build_state);
        let active_builds = Arc::clone(&runtime.host.session.build_broker.active_builds);
        let counted = || build_state.lock().unwrap().failed_gates;

        // A failure is counted as its attempt disappears, never beside it: a
        // running gate is described by what it began with.
        let failing = ActiveBrokerBuild::begin(&build_state, &active_builds).unwrap();
        failing.bind_preview(PreviewScope::Bundle).unwrap();
        failing.note_failed();
        assert_eq!(runtime.snapshot(None).build_failures, Some(0));
        drop(failing);
        assert_eq!(counted(), 1);

        let second = ActiveBrokerBuild::begin(&build_state, &active_builds).unwrap();
        second.bind_preview(PreviewScope::Bundle).unwrap();
        let running = runtime.snapshot(None);
        assert_eq!(running.build_failures, Some(1));
        assert_eq!(
            authoritative_gate_status_text(
                Duration::from_secs(9),
                running.build_authoritative,
                None,
                None,
                running.build_failures,
                None,
            ),
            "Authoritative gate (failed 1 time) running for 9s"
        );
        // How far the gate has got through its jobs comes first, and what
        // this one gate has already failed sits before the count of gates,
        // so a long run is not read as a healthy one.
        let jobs = GateJobCounts {
            pending: 5,
            running: 2,
            passed: 12,
            proven: 30,
            failed: 0,
        };
        assert_eq!(
            authoritative_gate_status_text(
                Duration::from_secs(9),
                running.build_authoritative,
                Some(&jobs),
                None,
                running.build_failures,
                Some(2),
            ),
            "Authoritative gate (12 of 19 jobs passed, 2 running, 30 proven earlier, \
2 checks have already failed, failed 1 time) running for 9s"
        );
        assert_eq!(
            authoritative_gate_status_text(
                Duration::from_secs(9),
                false,
                None,
                None,
                None,
                Some(1),
            ),
            "Build (1 check has already failed) running for 9s"
        );
        second.note_succeeded();
        drop(second);
        assert_eq!(counted(), 1);

        // A message the host refused was never posted; one it took is the
        // next thing the person is waiting on.
        runtime
            .host
            .note_message_posted(&HostCommandOutcome::Refused(
                "no agent runs this chat".to_owned(),
            ));
        assert_eq!(counted(), 1);
        runtime
            .host
            .note_message_posted(&HostCommandOutcome::Message(MessageDisposition::Hold));
        assert_eq!(
            counted(),
            0,
            "a message waiting its turn in the outbox has still been written"
        );

        // A chat with no gate running says nothing about failures at all,
        // because there is no line for it to say it on.
        assert_eq!(runtime.snapshot(None).build_failures, None);
    }

    #[test]
    fn a_chats_header_says_its_gate_is_queued_while_it_waits_for_the_host() {
        let (_temporary, host, chat) = test_hosted_single_chat(853);
        let runtime = test_chat_host_runtime(
            host,
            chat,
            "22222222-3333-4444-8555-666666666666",
            "89abcdef0123456789abcdef01234567",
            "i-53-81234567.sock",
        );
        let build_state = Arc::clone(&runtime.host.session.build_broker.build_state);
        let active_builds = Arc::clone(&runtime.host.session.build_broker.active_builds);
        let waiting = ActiveBrokerBuild::begin(&build_state, &active_builds).unwrap();
        waiting.bind_preview(PreviewScope::Bundle).unwrap();
        waiting.note_phase("running", None);

        let snapshot = runtime.snapshot(None);
        let attempt = snapshot
            .build_attempt_id
            .clone()
            .expect("a running gate names its attempt");
        let shown = |record: serde_json::Value| {
            let mut record = record;
            record["attempt_id"] = serde_json::json!(attempt);
            let status: seeddesk_workflow::sdscheduler_ipc::OverallStatus =
                serde_json::from_value(serde_json::json!({ "attempts": [record] })).unwrap();
            seeddesk_workflow::live_gate::observe_in(&status, &attempt).unwrap()
        };

        // Its record says it waits, and a gate that has begun nothing names
        // no finish however the record estimates it.
        let queued =
            shown(serde_json::json!({"queued": true, "eta_unix_ms": 4_102_444_800_000_u64}));
        assert!(queued.queued);
        assert_eq!(queued.finish_unix_ms, None);
        assert_eq!(
            queued_gate_status_text(
                Duration::from_secs(9),
                snapshot.build_authoritative,
                snapshot.build_failures,
            ),
            "Authoritative gate (failed 0 times) queued for 9s"
        );

        let running = shown(serde_json::json!({"phase": "running"}));
        assert!(!running.queued);
        assert_eq!(
            authoritative_gate_status_text(
                Duration::from_secs(9),
                snapshot.build_authoritative,
                running.jobs.as_ref(),
                None,
                snapshot.build_failures,
                running.failed_checks,
            ),
            "Authoritative gate (failed 0 times) running for 9s"
        );
        drop(waiting);
    }

    /// A dead provider's stale task count is never retracted by replacement providers and would
    /// permanently prevent post-turn observation from lowering the dispatch barrier, wedging offers
    /// and the outbox.
    #[test]
    fn a_dead_providers_work_counts_stop_holding_the_chat_busy() {
        // This test supplies the observation result; no worker may race it
        // for the one-slot completion channel.
        let _held = crate::host::runtime::scheduling_tests::HeldCompletions::new();
        let (_temporary, host, chat) = test_hosted_single_chat(811);
        let identity = host.session.workspace.identity.clone();
        let mut runtime = test_chat_host_runtime(
            host,
            chat,
            "77777777-8888-4999-8aaa-bbbbbbbbbbbb",
            "fedcba9876543210fedcba9876543210",
            "i-811-f6543210.sock",
        );
        runtime.core.status = ChatStatus::Ready;
        runtime.core.background_tasks = 1;
        runtime.core.live_subordinate_agents = 1;
        runtime.refresh_before_dispatch = true;
        runtime.next_workspace_refresh = seeddesk_core::clock::behaviour();
        assert!(
            runtime.host.session.runner.is_none(),
            "the fixture must leave no provider process to speak for the count"
        );
        assert!(agent_is_working(
            &runtime.core.status,
            runtime.core.background_tasks,
            runtime.core.live_subordinate_agents,
        ));
        assert_eq!(runtime.snapshot(None).live_subordinate_agents, 1);
        assert_eq!(
            runtime.snapshot(None).candidate_action,
            None,
            "the standing barrier withholds every offer, which is what makes the phantom fatal"
        );

        runtime.tick();

        assert_eq!(
            runtime.core.background_tasks, 0,
            "a report nothing can retract must not outlive the process that made it"
        );
        assert_eq!(
            runtime.core.live_subordinate_agents, 0,
            "collaboration processes die at the same provider boundary"
        );
        assert!(
            !agent_is_working(
                &runtime.core.status,
                runtime.core.background_tasks,
                runtime.core.live_subordinate_agents,
            ),
            "and the chat must read as the resting chat it is"
        );
        let pending = runtime
            .workspace_observation_pending
            .expect("the barrier's own observation is finally scheduled");
        assert!(pending.required_before_dispatch);

        runtime
            .workspace_observation_sender
            .try_send(WorkspaceObservationResult {
                spend_observation: None,
                serial: pending.serial,
                chat_identity: identity,
                workspace_path: runtime.host.session.workspace.path.clone(),
                workspace_epoch: Some(pending.workspace_epoch),
                outcome: Ok(WorkspaceObservation::Local {
                    assessment: Box::new(runtime.host.session.workspace_assessment.clone()),
                    build_input_stamp: runtime.host.session.build_input_stamp.clone(),
                    build_readiness: runtime.host.session.build_readiness,
                    build_state_revision: runtime.host.session.build_state_revision,
                    incoming_merge_forecast: None,
                }),
                settled: true,
                checkout_departures: None,
            })
            .unwrap();
        runtime.tick();
        assert!(
            !runtime.refresh_before_dispatch,
            "the chat must be free to offer its candidate and send its queue again"
        );
    }

    /// After a green gate, observation often finds unchanged HEAD/cleanliness, so lowering the
    /// post-turn barrier alone must bump `revision` or polling windows get `NotModified` and keep
    /// hiding the Try offer.
    #[test]
    fn lowering_the_barrier_alone_advances_the_revision() {
        let (_temporary, host, chat) = test_hosted_single_chat(816);
        assert_barrier_lowering_is_a_snapshot_change(host, chat, 816);
    }

    /// The report came from a mixed chat, which stands Ready with no runner
    /// between models; the barrier's observation lowers it the same way.
    #[test]
    fn lowering_the_barrier_alone_advances_the_revision_in_a_mixed_chat() {
        let (_temporary, host, chat) = test_hosted_mixed_chat(817);
        assert_barrier_lowering_is_a_snapshot_change(host, chat, 817);
    }

    fn assert_barrier_lowering_is_a_snapshot_change(
        host: HostedChat,
        chat: ConversationCore,
        chat_id: u64,
    ) {
        let identity = host.session.workspace.identity.clone();
        let epoch = "77777777-8888-4999-8aaa-bbbbbbbbbbbb";
        let nonce = "fedcba9876543210fedcba9876543210";
        let mut runtime = test_chat_host_runtime(
            host,
            chat,
            epoch,
            nonce,
            &format!("i-{chat_id}-f6543210.sock"),
        );
        runtime.core.status = ChatStatus::Ready;
        runtime.refresh_before_dispatch = true;
        let pending = HostWorkspaceObservationPending {
            serial: 91,
            workspace_epoch: runtime.host.session.workspace_observation_epoch,
            provider_turn_epoch: runtime.provider_turn_epoch(),
            required_before_dispatch: true,
        };
        runtime.workspace_observation_pending = Some(pending);
        // Let the first tick's own housekeeping settle so the revision that
        // is recorded is the one a window would be polling with.
        runtime.tick();
        assert!(runtime.refresh_before_dispatch);
        let fenced_revision = runtime.revision;
        let fenced = runtime.snapshot(None);
        assert!(fenced.submission_fenced);
        assert_eq!(fenced.candidate_action, None);

        runtime
            .workspace_observation_sender
            .try_send(WorkspaceObservationResult {
                spend_observation: None,
                serial: pending.serial,
                chat_identity: identity,
                workspace_path: runtime.host.session.workspace.path.clone(),
                workspace_epoch: Some(pending.workspace_epoch),
                outcome: Ok(WorkspaceObservation::Local {
                    assessment: Box::new(runtime.host.session.workspace_assessment.clone()),
                    build_input_stamp: runtime.host.session.build_input_stamp.clone(),
                    build_readiness: runtime.host.session.build_readiness,
                    build_state_revision: runtime.host.session.build_state_revision,
                    incoming_merge_forecast: None,
                }),
                settled: true,
                checkout_departures: None,
            })
            .unwrap();
        runtime.tick();

        assert!(!runtime.refresh_before_dispatch);
        assert_ne!(
            runtime.revision, fenced_revision,
            "the fence lowering is a change the snapshot revision must carry"
        );
        let response = runtime.answer_ipc(&test_chat_host_wire_request(
            "e1e1e1e1-f2f2-4a3a-8b4b-c5c5c5c5c5c5",
            epoch,
            nonce,
            ChatHostWireCommand::Snapshot {
                since_revision: Some(fenced_revision),
                after_transcript_ordinal: None,
                merge_manager_hold: None,
                question_routing: None,
                merge_manager_socket: None,
            },
        ));
        assert!(response.ok, "error: {:?}", response.error);
        let Some(ChatHostWirePayload::Snapshot { snapshot }) = response.payload else {
            panic!(
                "a window that last saw the fenced revision must be handed the lowered fence, \
                 not NotModified: {:?}",
                response.payload
            );
        };
        assert!(
            !snapshot.submission_fenced,
            "the snapshot the window is handed says the fence is down"
        );
    }

    #[test]
    fn collaboration_work_rejects_an_observation_that_could_predate_its_edits() {
        let (_temporary, host, chat) = test_hosted_single_chat(813);
        let identity = host.session.workspace.identity.clone();
        let mut runtime = test_chat_host_runtime(
            host,
            chat,
            "77777777-8888-4999-8aaa-bbbbbbbbbbbb",
            "fedcba9876543210fedcba9876543210",
            "i-813-f6543210.sock",
        );
        runtime.core.status = ChatStatus::Ready;
        runtime.core.live_subordinate_agents = 1;
        runtime.refresh_before_dispatch = true;
        let serial = 71;
        let workspace_epoch = runtime.host.session.workspace_observation_epoch;
        runtime.workspace_observation_pending = Some(HostWorkspaceObservationPending {
            serial,
            workspace_epoch,
            provider_turn_epoch: runtime.provider_turn_epoch(),
            required_before_dispatch: true,
        });
        let prior_assessment = runtime.host.session.workspace_assessment.clone();
        runtime
            .workspace_observation_sender
            .try_send(WorkspaceObservationResult {
                spend_observation: None,
                serial,
                chat_identity: identity,
                workspace_path: runtime.host.session.workspace.path.clone(),
                workspace_epoch: Some(workspace_epoch),
                outcome: Ok(WorkspaceObservation::Local {
                    assessment: Box::new(WorkspaceAssessment::failed(
                        "this result may have raced a subordinate edit",
                    )),
                    build_input_stamp: runtime.host.session.build_input_stamp.clone(),
                    build_readiness: runtime.host.session.build_readiness,
                    build_state_revision: runtime.host.session.build_state_revision,
                    incoming_merge_forecast: None,
                }),
                settled: true,
                checkout_departures: None,
            })
            .unwrap();

        assert!(!runtime.poll_workspace_observation_result());
        assert_eq!(
            runtime.host.session.workspace_assessment, prior_assessment,
            "an observation that can predate live collaboration work is never adopted"
        );
        assert!(runtime.refresh_before_dispatch);
        assert!(runtime.workspace_observation_pending.is_none());

        runtime.core.live_subordinate_agents = 0;
        runtime.tick();
        assert!(
            runtime
                .workspace_observation_pending
                .is_some_and(|pending| pending.required_before_dispatch),
            "the final child event schedules a fresh post-work observation"
        );
    }

    #[test]
    fn the_stop_control_asks_the_provider_to_end_every_reported_task() {
        let (_temporary, mut host, chat) = test_hosted_single_chat(815);
        let capture = host.session.workspace.path.join("stop-requests.log");
        let mut command = Command::new("/bin/sh");
        command
            .arg("-c")
            .arg(format!("exec cat > {}", capture.display())); // atomic-write: exempt captured provider input, a live stream
        install_test_claude_runner(&mut host, command);
        let epoch = "77777777-8888-4999-8aaa-bbbbbbbbbbbb";
        let nonce = "fedcba9876543210fedcba9876543210";
        let mut runtime = test_chat_host_runtime(host, chat, epoch, nonce, "i-815-f6543210.sock");
        runtime.core.status = ChatStatus::Ready;
        runtime.core.adopt_background_tasks(
            vec![
                test_background_task("b1", "watch the gate log"),
                test_background_task("b2", "poll the artifact directory"),
            ],
            5,
        );
        // The control exists for the wedged state itself, so the standing
        // post-turn barrier must not refuse it.
        runtime.refresh_before_dispatch = true;

        let response = runtime.answer_ipc(&test_chat_host_wire_request(
            "d1d1d1d1-e2e2-4f3f-8a4a-b5b5b5b5b5b5",
            epoch,
            nonce,
            ChatHostWireCommand::StopBackgroundTasks,
        ));
        assert!(response.ok, "error: {:?}", response.error);
        assert!(matches!(
            response.payload,
            Some(ChatHostWirePayload::Command { accepted: true, .. })
        ));

        // The provider writer flushes asynchronously and `cat` copies what
        // arrives in place: wait for both requests' whole lines, since a
        // half-copied second line already counts as one of `lines()`.
        let deadline = test_deadline(Duration::from_secs(10));
        seeddesk_wait::Changes::of(capture.parent().unwrap())
            .unwrap()
            .wait_until(
                &|| seeddesk_test_seal::hang_guard::remaining(deadline),
                || {
                    fs::read_to_string(&capture)
                        .unwrap_or_default()
                        .matches('\n')
                        .count()
                        >= 2
                },
            )
            .unwrap();
        let written = fs::read_to_string(&capture).unwrap_or_default();
        let requests: Vec<Value> = written
            .lines()
            .map(|line| serde_json::from_str(line).expect("each request is one JSON line"))
            .collect();
        assert_eq!(requests.len(), 2, "one stop request per reported task");
        for request in &requests {
            assert_eq!(
                request.pointer("/request/subtype").and_then(Value::as_str),
                Some("stop_task")
            );
            assert!(request
                .get("request_id")
                .and_then(Value::as_str)
                .is_some_and(|id| id.starts_with(CLAUDE_STOP_TASK_REQUEST_PREFIX)));
        }
        let task_ids: Vec<&str> = requests
            .iter()
            .filter_map(|request| request.pointer("/request/task_id").and_then(Value::as_str))
            .collect();
        assert_eq!(task_ids, ["b1", "b2"]);

        // With nothing reported, the same press is news rather than work.
        runtime.core.clear_background_tasks();
        let response = runtime.answer_ipc(&test_chat_host_wire_request(
            "d2d2d2d2-e2e2-4f3f-8a4a-b5b5b5b5b5b5",
            epoch,
            nonce,
            ChatHostWireCommand::StopBackgroundTasks,
        ));
        assert!(response.ok);
        assert!(matches!(
            response.payload,
            Some(ChatHostWirePayload::Command { accepted: true, .. })
        ));
    }

    /// Changing the task set restarts the quiescence clock and clears any overdue spell while
    /// preserving the answer-end timestamp; leaving `Ready` clears the spell entirely.
    #[test]
    fn the_quiescence_clock_restarts_when_the_task_set_changes() {
        let (_temporary, host, chat) = test_hosted_single_chat(814);
        let mut runtime = test_chat_host_runtime(
            host,
            chat,
            "77777777-8888-4999-8aaa-bbbbbbbbbbbb",
            "fedcba9876543210fedcba9876543210",
            "i-814-f6543210.sock",
        );
        runtime.core.status = ChatStatus::Ready;
        runtime.core.adopt_background_tasks(
            vec![
                test_background_task("b1", "watch the gate log"),
                test_background_task("b2", "poll the artifact directory"),
            ],
            1_000,
        );
        assert!(runtime.observe_background_quiescence());
        let began = runtime
            .background_quiescence
            .as_ref()
            .expect("the quiet spell begins with the resting report")
            .since_unix_ms;

        runtime.background_quiescence.as_mut().unwrap().grace_from =
            seeddesk_core::clock::behaviour()
                .checked_sub(BACKGROUND_TASK_QUIESCENCE_GRACE)
                .unwrap();
        assert!(runtime.observe_background_quiescence());
        assert!(runtime.background_tasks_overdue());

        runtime.core.adopt_background_tasks(
            vec![test_background_task("b2", "poll the artifact directory")],
            2_000,
        );
        assert!(runtime.observe_background_quiescence());
        assert!(
            !runtime.background_tasks_overdue(),
            "a set that changed is a set something is still tending"
        );
        let quiescence = runtime.background_quiescence.as_ref().unwrap();
        assert!(
            seeddesk_core::clock::behaviour_since(quiescence.grace_from)
                < BACKGROUND_TASK_QUIESCENCE_GRACE,
            "the grace clock restarted with the change"
        );
        assert_eq!(
            quiescence.since_unix_ms, began,
            "the answer's recorded end does not move with the set"
        );

        runtime.core.status = ChatStatus::Waiting;
        assert!(runtime.observe_background_quiescence());
        assert!(
            runtime.background_quiescence.is_none(),
            "a running turn is not a quiet spell"
        );
    }

    /// Once quiescence grace expires, post-turn observation lowers the barrier and restores
    /// offers/outbox while leaving the live background tasks themselves untouched.
    #[test]
    fn overdue_background_tasks_stop_holding_the_chat_busy() {
        let _held = crate::host::runtime::scheduling_tests::HeldCompletions::new();
        let (_temporary, mut host, chat) = test_hosted_single_chat(812);
        let identity = host.session.workspace.identity.clone();
        install_test_claude_runner(&mut host, Command::new("/bin/cat"));
        let mut runtime = test_chat_host_runtime(
            host,
            chat,
            "77777777-8888-4999-8aaa-bbbbbbbbbbbb",
            "fedcba9876543210fedcba9876543210",
            "i-812-f6543210.sock",
        );
        runtime.core.status = ChatStatus::Ready;
        runtime
            .core
            .adopt_background_tasks(vec![test_background_task("b1", "watch the gate log")], 5);
        runtime.refresh_before_dispatch = true;
        runtime.next_workspace_refresh = seeddesk_core::clock::behaviour();

        runtime.tick();
        assert!(
            runtime.workspace_observation_pending.is_none(),
            "within the grace the reported tasks still count as work"
        );
        assert!(!runtime.background_tasks_overdue());
        let snapshot = runtime.snapshot(None);
        assert!(!snapshot.background_tasks_overdue);
        assert!(
            snapshot.background_tasks_quiet_since_unix_ms.is_some(),
            "the snapshot names when the answer ended so a window can show its age"
        );
        assert_eq!(snapshot.candidate_action, None);

        runtime
            .background_quiescence
            .as_mut()
            .expect("the quiet spell is being measured")
            .grace_from = seeddesk_core::clock::behaviour()
            .checked_sub(BACKGROUND_TASK_QUIESCENCE_GRACE)
            .expect("test clock reaches back one grace period");
        runtime.tick();
        assert!(runtime.background_tasks_overdue());
        assert!(runtime.snapshot(None).background_tasks_overdue);
        let pending = runtime
            .workspace_observation_pending
            .expect("the overdue spell lets the barrier's observation run despite the tasks");
        assert!(pending.required_before_dispatch);

        runtime
            .workspace_observation_sender
            .try_send(WorkspaceObservationResult {
                spend_observation: None,
                serial: pending.serial,
                chat_identity: identity,
                workspace_path: runtime.host.session.workspace.path.clone(),
                workspace_epoch: Some(pending.workspace_epoch),
                outcome: Ok(WorkspaceObservation::Local {
                    assessment: Box::new(runtime.host.session.workspace_assessment.clone()),
                    build_input_stamp: runtime.host.session.build_input_stamp.clone(),
                    build_readiness: runtime.host.session.build_readiness,
                    build_state_revision: runtime.host.session.build_state_revision,
                    incoming_merge_forecast: None,
                }),
                settled: true,
                checkout_departures: None,
            })
            .unwrap();
        runtime.tick();
        assert!(
            !runtime.refresh_before_dispatch,
            "the chat is free to offer its candidate and send its queue again"
        );
        assert_eq!(
            runtime.core.background_tasks, 1,
            "the tasks themselves are untouched"
        );
    }

    /// A mid-turn barrier (e.g. from a collaboration announcement) cannot clear until the turn
    /// ends, so steering messages the active turn can take must bypass it instead of bouncing as
    /// "busy looking at its files".
    #[test]
    fn a_message_the_running_turn_can_take_passes_the_post_turn_barrier() {
        let (_temporary, mut host, chat) = test_hosted_single_chat(814);
        install_test_claude_runner(&mut host, Command::new("/bin/cat"));
        set_test_claude_turn_running(&mut host);
        let epoch = "77777777-8888-4999-8aaa-bbbbbbbbbbbb";
        let nonce = "fedcba9876543210fedcba9876543210";
        let mut runtime = test_chat_host_runtime(host, chat, epoch, nonce, "i-814-f6543210.sock");
        runtime.core.status = ChatStatus::Streaming;
        runtime.core.live_subordinate_agents = 1;
        runtime.refresh_before_dispatch = true;

        assert!(
            !runtime.snapshot(None).submission_fenced,
            "the window is told it may send: the running turn takes what is written"
        );
        assert_eq!(
            runtime.snapshot(None).candidate_action,
            None,
            "the offers themselves keep waiting for the observation"
        );
        let response = runtime.answer_ipc(&test_chat_host_wire_request(
            "a1a1a1a1-b2b2-4c3c-8d4d-e5e5e5e5e5e5",
            epoch,
            nonce,
            ChatHostWireCommand::Submit {
                text: "go the other way".to_owned(),
                agent: None,
            },
        ));
        assert!(response.ok, "error: {:?}", response.error);
        assert!(matches!(
            response.payload,
            Some(ChatHostWirePayload::Command { accepted: true, .. })
        ));
        assert!(
            runtime
                .host
                .session
                .runner
                .as_ref()
                .unwrap()
                .delivery_in_flight
                .is_none(),
            "the durable acknowledgement precedes provider dispatch"
        );
        runtime.tick();
        let runner = runtime.host.session.runner.as_ref().unwrap();
        assert_eq!(
            runner
                .delivery_in_flight
                .as_ref()
                .map(|delivery| delivery.disposition),
            Some(MessageDisposition::Steer),
            "the dispatcher steers the running turn without waiting for its end"
        );
        assert!(
            runtime.refresh_before_dispatch,
            "the barrier itself still stands for the work that ends the turn"
        );

        // Between turns the same barrier holds a message that would open one.
        let runner = runtime.host.session.runner.as_mut().unwrap();
        runner.pending.clear();
        runner.delivery_in_flight = None;
        match &mut runner.client {
            AgentClient::Claude(client) => client.turn_active = false,
            _ => unreachable!("the test runner is a Claude client"),
        }
        runtime.host.session.store_pending_messages().unwrap();
        runtime.core.status = ChatStatus::Ready;
        assert!(runtime.snapshot(None).submission_fenced);
        let response = runtime.answer_ipc(&test_chat_host_wire_request(
            "b1b1b1b1-c2c2-4d3d-8e4e-f5f5f5f5f5f5",
            epoch,
            nonce,
            ChatHostWireCommand::Submit {
                text: "must wait for the observation".to_owned(),
                agent: None,
            },
        ));
        assert!(!response.ok && response.retryable, "{response:?}");
        assert_eq!(runtime.host.session.durable_pending_message_count(), 0);
    }

    /// Covers a durable outbox message queued while idle with background tasks: once a task wakes a
    /// new turn under the barrier, the host tick must deliver it into that turn rather than waiting
    /// out the barrier.
    #[test]
    fn the_tick_puts_a_waiting_message_into_the_turn_the_barrier_stands_over() {
        let (_temporary, mut host, chat) = test_hosted_single_chat(815);
        install_test_claude_runner(&mut host, Command::new("/bin/cat"));
        set_test_claude_turn_running(&mut host);
        host.session
            .runner
            .as_mut()
            .unwrap()
            .pending
            .push_back(PendingMessage::unsent("go the other way".to_owned()));
        host.session.store_pending_messages().unwrap();
        let mut runtime = test_chat_host_runtime(
            host,
            chat,
            "77777777-8888-4999-8aaa-bbbbbbbbbbbb",
            "fedcba9876543210fedcba9876543210",
            "i-815-f6543210.sock",
        );
        runtime.core.status = ChatStatus::Streaming;
        runtime.core.live_subordinate_agents = 1;
        runtime.refresh_before_dispatch = true;

        runtime.tick();

        let runner = runtime.host.session.runner.as_ref().unwrap();
        assert_eq!(
            runner
                .delivery_in_flight
                .as_ref()
                .map(|delivery| delivery.disposition),
            Some(MessageDisposition::Steer)
        );
        assert!(runtime.refresh_before_dispatch);
    }

    /// Mark the installed test provider as running a turn it has already
    /// named a frame back for, which is what lets that turn take a message.
    fn set_test_claude_turn_running(host: &mut HostedChat) {
        match &mut host.session.runner.as_mut().unwrap().client {
            AgentClient::Claude(client) => {
                client.turn_active = true;
                client.lifecycle_correlated = true;
            }
            _ => unreachable!("the test runner is a Claude client"),
        }
    }

    /// A live Claude provider over `command`, so a runtime test can hold
    /// background tasks that no dead-provider sweep clears.
    fn install_test_claude_runner(host: &mut HostedChat, command: Command) {
        let identity = host.session.workspace.identity.clone();
        let agent_identity =
            AgentIdentity::of_chat(ChatAgent::chosen(AgentModel::ClaudeOpus), &identity)
                .unwrap()
                .unwrap();
        let process = AgentProcess::start(command, Backend::Claude).unwrap();
        host.session.runner = Some(AgentRunner {
            egress_proxy: None,
            identity: agent_identity.clone(),
            client: AgentClient::Claude(ClaudeClient {
                account: None,
                process,
                stream: ClaudeStream::default(),
                session_id: agent_identity.claude_session,
                model: agent_identity.model,
                resumed: false,
                ready: true,
                turn_active: false,
                awaiting_command: None,
                lifecycle_correlated: false,
                stop_task_serial: 0,
            }),
            stream_ended: false,
            session_recorded: true,
            session_problem_reported: false,
            pending: VecDeque::new(),
            pending_event: None,
            delivery_in_flight: None,
            turn_epoch: 0,
            last_turn_activity_at: None,
            last_protocol_evidence_at: None,
            latest_status_evidence_at: None,
        });
    }

    fn test_background_task(task_id: &str, description: &str) -> RetainedBackgroundTask {
        RetainedBackgroundTask {
            task_id: task_id.to_owned(),
            task_type: "local_bash".to_owned(),
            description: description.to_owned(),
            first_observed_unix_ms: 0,
        }
    }
}
