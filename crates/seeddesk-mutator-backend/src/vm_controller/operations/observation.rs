//! Desktop observations, stable waits, snapshots, and FPS measurement.

use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};

use anyhow::{bail, ensure, Context, Result};
use seeddesk_core::{
    desktop_observation::{
        DesktopObservation, ObservedLaunch, ObservedWindow, DESKTOP_OBSERVATION_SCHEMA,
        MAX_OBSERVED_LAUNCHES, MAX_OBSERVED_WINDOWS,
    },
    performance::Snapshot,
};
use serde_json::{json, Value};

use super::super::guest::Guest;
use super::super::guest::GUEST_COMMAND_TIMEOUT;
use super::super::process::bounded;
use super::super::process::shell_quote;
use super::super::request::VmRequestStop;
use crate::vm_bridge::{
    VmObservationCondition, VmPortalOutcome, VmPortalReply, MAX_DISPLAY_INDEX,
    MAX_OBSERVATION_HANDLE_BYTES, MAX_OBSERVATION_WAIT_MS, MAX_STABLE_MS, MIN_STABLE_MS,
};
use crate::vm_lease::VmAuthority;

/// Broker observation is an in-memory event-loop query. This transport bound
/// leaves headroom for a loaded guest without allowing one poll to consume a
/// semantic wait's whole minute.
pub(in super::super) const DESKTOP_OBSERVATION_TIMEOUT: Duration = Duration::from_secs(10);
pub(in super::super) const DESKTOP_OBSERVATION_POLL: Duration = Duration::from_millis(100);
pub(in super::super) const MAX_DESKTOP_OBSERVATION_BYTES: usize = 256 * 1024;

pub(in super::super) fn read_desktop_observation(guest: &Guest) -> Result<DesktopObservation> {
    let output = guest.ssh(
        "timeout 8s /opt/seeddesk/seeddeskctl observe-desktop",
        DESKTOP_OBSERVATION_TIMEOUT,
    )?;
    if !output.status.success() {
        bail!(
            "read canonical desktop observation failed with status {}: {}",
            output.status,
            bounded(&String::from_utf8_lossy(&output.stderr), 512)
        );
    }
    ensure!(
        output.stdout.len() <= MAX_DESKTOP_OBSERVATION_BYTES,
        "canonical desktop observation exceeds its byte limit"
    );
    let observation: DesktopObservation =
        serde_json::from_slice(&output.stdout).context("decode canonical desktop observation")?;
    ensure!(
        observation.schema == DESKTOP_OBSERVATION_SCHEMA,
        "canonical desktop observation has unsupported schema {}",
        observation.schema
    );
    ensure!(
        !observation.session_id.is_empty()
            && observation.session_id.len() <= 64
            && !observation.session_id.contains(':'),
        "canonical desktop observation has an invalid session identity"
    );
    ensure!(
        observation.launches.len() <= MAX_OBSERVED_LAUNCHES
            && observation.windows.len() <= MAX_OBSERVED_WINDOWS
            && observation.launches_total >= observation.launches.len()
            && observation.windows_total >= observation.windows.len()
            && observation.launches_complete
                == (observation.launches_total == observation.launches.len())
            && observation.windows_complete
                == (observation.windows_total == observation.windows.len()),
        "canonical desktop observation violates its collection bounds"
    );
    let output_indexes = observation
        .outputs
        .iter()
        .map(|output| output.index)
        .collect::<BTreeSet<_>>();
    let launch_serials = observation
        .launches
        .iter()
        .map(|launch| launch.serial)
        .collect::<BTreeSet<_>>();
    let window_ids = observation
        .windows
        .iter()
        .map(|window| window.id)
        .collect::<BTreeSet<_>>();
    ensure!(
        output_indexes.len() == observation.outputs.len()
            && launch_serials.len() == observation.launches.len()
            && window_ids.len() == observation.windows.len(),
        "canonical desktop observation repeats an object identity"
    );
    Ok(observation)
}

pub(in super::super) fn observation_handle(
    kind: &str,
    authority: VmAuthority,
    session_id: &str,
    identity: u64,
) -> String {
    format!(
        "{kind}:{}:{}:{session_id}:{identity}",
        authority.epoch, authority.incarnation
    )
}

pub(in super::super) fn window_handle(
    guest: &Guest,
    observation: &DesktopObservation,
    identity: u64,
) -> String {
    observation_handle("window", guest.authority, &observation.session_id, identity)
}

pub(in super::super) fn launch_handle(
    guest: &Guest,
    observation: &DesktopObservation,
    identity: u64,
) -> String {
    observation_handle("launch", guest.authority, &observation.session_id, identity)
}

pub(in super::super) fn launch_json(
    guest: &Guest,
    observation: &DesktopObservation,
    launch: &ObservedLaunch,
) -> Value {
    json!({
        "handle": launch_handle(guest, observation, launch.serial),
        "application_id": launch.application_id,
        "process": launch.process,
    })
}

pub(in super::super) fn window_json(
    guest: &Guest,
    observation: &DesktopObservation,
    window: &ObservedWindow,
) -> Value {
    json!({
        "handle": window_handle(guest, observation, window.id),
        "application_id": window.application_id,
        "launch_handle": window.launch_serial.map(|serial| launch_handle(guest, observation, serial)),
        "mapped": window.mapped,
        "shown": window.shown,
        "focused": window.focused,
        "geometry": window.geometry,
        "output": window.output,
        "maximized": window.maximized,
        "fullscreen": window.fullscreen,
    })
}

pub(in super::super) fn observation_json(guest: &Guest, observation: &DesktopObservation) -> Value {
    json!({
        "schema": observation.schema,
        "scope": {
            "epoch": guest.authority.epoch,
            "incarnation": guest.authority.incarnation,
            "session_id": observation.session_id,
        },
        "revision_oid": guest.revision_oid,
        "accepted": guest.accepted,
        "sequence": observation.sequence,
        "broker_build_id": observation.broker_build_id,
        "desktop_build_id": observation.desktop_build_id,
        "coordinate_space": "desktop_logical",
        "launches_total": observation.launches_total,
        "launches_complete": observation.launches_complete,
        "windows_total": observation.windows_total,
        "windows_complete": observation.windows_complete,
        "outputs": observation.outputs,
        "launches": observation.launches.iter().map(|launch| launch_json(guest, observation, launch)).collect::<Vec<_>>(),
        "windows": observation.windows.iter().map(|window| window_json(guest, observation, window)).collect::<Vec<_>>(),
    })
}

pub(in super::super) fn observe_windows(guest: &Guest) -> Result<VmPortalReply> {
    let observation = read_desktop_observation(guest)?;
    Ok(VmPortalReply::new(
        VmPortalOutcome::Ok,
        format!(
            "Observed {} running launch(es) and {} canonical window(s) in this guest incarnation.",
            observation.launches.len(),
            observation.windows.len()
        ),
        json!({"observation": observation_json(guest, &observation)}),
    ))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(in super::super) enum ObservationSelector {
    Window { session_id: String, id: u64 },
    Launch { session_id: String, serial: u64 },
    Application(String),
}

pub(in super::super) fn parse_observation_handle(
    authority: VmAuthority,
    session_id: &str,
    handle: &str,
    expected_kind: &str,
) -> std::result::Result<u64, String> {
    let fields = handle.split(':').collect::<Vec<_>>();
    if fields.len() != 5 || fields[0] != expected_kind {
        return Err(format!(
            "{expected_kind}_handle is malformed; call observe_windows again"
        ));
    }
    let epoch = fields[1].parse::<u64>().ok();
    let incarnation = fields[2].parse::<u64>().ok();
    let identity = fields[4].parse::<u64>().ok();
    if epoch != Some(authority.epoch)
        || incarnation != Some(authority.incarnation)
        || fields[3] != session_id
    {
        return Err(format!(
            "{expected_kind}_handle belongs to another VM grant, guest incarnation, or SeedDesk session; call observe_windows again"
        ));
    }
    identity
        .ok_or_else(|| format!("{expected_kind}_handle is malformed; call observe_windows again"))
}

pub(in super::super) fn observation_selector(
    guest: &Guest,
    observation: &DesktopObservation,
    window: Option<&str>,
    launch: Option<&str>,
    application: Option<&str>,
) -> std::result::Result<Option<ObservationSelector>, String> {
    if let Some(handle) = window {
        return parse_observation_handle(
            guest.authority,
            &observation.session_id,
            handle,
            "window",
        )
        .map(|id| {
            Some(ObservationSelector::Window {
                session_id: observation.session_id.clone(),
                id,
            })
        });
    }
    if let Some(handle) = launch {
        return parse_observation_handle(
            guest.authority,
            &observation.session_id,
            handle,
            "launch",
        )
        .map(|serial| {
            Some(ObservationSelector::Launch {
                session_id: observation.session_id.clone(),
                serial,
            })
        });
    }
    Ok(application.map(|application| ObservationSelector::Application(application.to_owned())))
}

pub(in super::super) fn selector_json(
    guest: &Guest,
    selector: Option<&ObservationSelector>,
) -> Value {
    match selector {
        Some(ObservationSelector::Window { session_id, id }) => json!({
            "window_handle": observation_handle("window", guest.authority, session_id, *id),
        }),
        Some(ObservationSelector::Launch { session_id, serial }) => json!({
            "launch_handle": observation_handle("launch", guest.authority, session_id, *serial),
        }),
        Some(ObservationSelector::Application(application_id)) => {
            json!({"application_id": application_id})
        }
        None => Value::Null,
    }
}

pub(in super::super) fn selector_session_id(selector: &ObservationSelector) -> Option<&str> {
    match selector {
        ObservationSelector::Window { session_id, .. }
        | ObservationSelector::Launch { session_id, .. } => Some(session_id),
        ObservationSelector::Application(_) => None,
    }
}

pub(in super::super) fn selector_matches_window(
    selector: &ObservationSelector,
    observation: &DesktopObservation,
    window: &ObservedWindow,
) -> bool {
    match selector {
        ObservationSelector::Window { session_id, id } => {
            session_id == &observation.session_id && *id == window.id
        }
        ObservationSelector::Launch { session_id, serial } => {
            session_id == &observation.session_id && window.launch_serial == Some(*serial)
        }
        ObservationSelector::Application(application_id) => {
            window.application_id.as_deref() == Some(application_id)
        }
    }
}

pub(in super::super) fn selector_is_present(
    selector: &ObservationSelector,
    observation: &DesktopObservation,
    matching_windows: &[&ObservedWindow],
) -> bool {
    if !matching_windows.is_empty() {
        return true;
    }
    match selector {
        ObservationSelector::Window { .. } => false,
        ObservationSelector::Launch { session_id, serial } => {
            session_id == &observation.session_id
                && observation
                    .launches
                    .iter()
                    .any(|launch| launch.serial == *serial)
        }
        ObservationSelector::Application(application_id) => observation
            .launches
            .iter()
            .any(|launch| launch.application_id == *application_id),
    }
}

pub(in super::super) fn condition_matches(
    condition: VmObservationCondition,
    matching_windows: &[&ObservedWindow],
    windows_complete: bool,
    specific_window_observed: bool,
    output: Option<u32>,
) -> bool {
    match condition {
        VmObservationCondition::Mapped => matching_windows.iter().any(|window| window.mapped),
        VmObservationCondition::Unmapped => {
            (windows_complete || specific_window_observed)
                && !matching_windows.iter().any(|window| window.mapped)
        }
        VmObservationCondition::Focused => matching_windows.iter().any(|window| window.focused),
        VmObservationCondition::OnOutput => matching_windows
            .iter()
            .any(|window| window.mapped && window.output == output),
        VmObservationCondition::Stable => false,
    }
}

pub(in super::super) fn condition_evidence(
    guest: &Guest,
    observation: &DesktopObservation,
    condition: VmObservationCondition,
    selector: &ObservationSelector,
    output: Option<u32>,
) -> (bool, Value) {
    let matching_windows = observation
        .windows
        .iter()
        .filter(|window| selector_matches_window(selector, observation, window))
        .collect::<Vec<_>>();
    let present = selector_is_present(selector, observation, &matching_windows);
    let specific_window_observed =
        matches!(selector, ObservationSelector::Window { .. }) && !matching_windows.is_empty();
    let matched = condition_matches(
        condition,
        &matching_windows,
        observation.windows_complete,
        specific_window_observed,
        output,
    );
    let conclusive = matched || observation.windows_complete || specific_window_observed;
    let handles = matching_windows
        .iter()
        .map(|window| window_handle(guest, observation, window.id))
        .collect::<Vec<_>>();
    (
        matched,
        json!({
            "selector_present": present,
            "matching_windows": handles,
            "mapped_windows": matching_windows.iter().filter(|window| window.mapped).count(),
            "focused_windows": matching_windows.iter().filter(|window| window.focused).count(),
            "observed_outputs": matching_windows.iter().filter_map(|window| window.output).collect::<BTreeSet<_>>(),
            "conclusive": conclusive,
        }),
    )
}

pub(in super::super) fn waited_millis(
    watchdog: seeddesk_core::clock::Watchdog,
    started: Instant,
) -> u64 {
    u64::try_from(watchdog.since(started).as_millis()).unwrap_or(u64::MAX)
}

pub(in super::super) const GUEST_DESKTOP_WAIT: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.vm_guest_desktop_wait");

#[allow(clippy::too_many_arguments)]
pub(in super::super) fn validate_observation_wait_arguments(
    condition: VmObservationCondition,
    window_handle: Option<&str>,
    launch_handle: Option<&str>,
    application_id: Option<&str>,
    output: Option<u32>,
    timeout_ms: u64,
    stable_ms: Option<u64>,
) -> Result<Option<Duration>> {
    ensure!(
        timeout_ms <= MAX_OBSERVATION_WAIT_MS,
        "semantic observation timeout exceeds its bound"
    );
    for handle in [window_handle, launch_handle].into_iter().flatten() {
        ensure!(
            !handle.is_empty() && handle.len() <= MAX_OBSERVATION_HANDLE_BYTES,
            "semantic observation handle violates its length bound"
        );
    }
    if let Some(application_id) = application_id {
        crate::vm_bridge::validate_application_id(application_id)?;
    }
    ensure!(
        output.is_none_or(|output| output <= MAX_DISPLAY_INDEX),
        "semantic observation output exceeds its bound"
    );
    let selectors = usize::from(window_handle.is_some())
        + usize::from(launch_handle.is_some())
        + usize::from(application_id.is_some());
    if condition == VmObservationCondition::Stable {
        ensure!(
            selectors == 0 && output.is_none(),
            "stable observation takes no selector or output"
        );
        let stable_ms = stable_ms.context("stable observation requires stable_ms")?;
        ensure!(
            (MIN_STABLE_MS..=MAX_STABLE_MS).contains(&stable_ms) && timeout_ms >= stable_ms,
            "stable observation duration violates its bounds"
        );
        Ok(Some(Duration::from_millis(stable_ms)))
    } else {
        ensure!(
            selectors == 1 && stable_ms.is_none(),
            "window-state observation requires exactly one selector and no stable_ms"
        );
        ensure!(
            (condition == VmObservationCondition::OnOutput) == output.is_some(),
            "only on_output observation takes a required output"
        );
        Ok(None)
    }
}

#[allow(clippy::too_many_arguments)]
pub(in super::super) fn wait_for_observation(
    guest: &Guest,
    condition: VmObservationCondition,
    window_handle_argument: Option<&str>,
    launch_handle_argument: Option<&str>,
    application_id: Option<&str>,
    output: Option<u32>,
    timeout_ms: u64,
    stable_ms: Option<u64>,
    stop: &VmRequestStop<'_>,
) -> Result<VmPortalReply> {
    let stable_duration = validate_observation_wait_arguments(
        condition,
        window_handle_argument,
        launch_handle_argument,
        application_id,
        output,
        timeout_ms,
        stable_ms,
    )?;
    let started = GUEST_DESKTOP_WAIT.now();
    let deadline = started + Duration::from_millis(timeout_ms);
    let mut observation = read_desktop_observation(guest)?;
    let selector = match observation_selector(
        guest,
        &observation,
        window_handle_argument,
        launch_handle_argument,
        application_id,
    ) {
        Ok(selector) => selector,
        Err(reason) => {
            return Ok(VmPortalReply::new(
                VmPortalOutcome::Refused,
                reason,
                json!({"observation": observation_json(guest, &observation)}),
            ));
        }
    };
    let selector_value = selector_json(guest, selector.as_ref());
    let mut stable_since = None;
    let mut stable_baseline = None;

    loop {
        stop.ensure_running("while waiting for canonical desktop state")?;
        if let Some(expected_session_id) = selector
            .as_ref()
            .and_then(selector_session_id)
            .filter(|expected| *expected != observation.session_id.as_str())
        {
            return Ok(VmPortalReply::new(
                VmPortalOutcome::Refused,
                "SeedDesk restarted while the condition was being observed; the handle is stale, so call observe_windows again.",
                json!({
                    "matched": false,
                    "condition": condition.wire(),
                    "selector": selector_value,
                    "output": output,
                    "waited_ms": waited_millis(GUEST_DESKTOP_WAIT, started),
                    "evidence": {
                        "expected_session_id": expected_session_id,
                        "observed_session_id": observation.session_id,
                        "conclusive": false,
                    },
                    "observation": observation_json(guest, &observation),
                }),
            ));
        }
        let (matched, evidence) = if condition == VmObservationCondition::Stable {
            if !observation.complete() {
                stable_since = None;
                stable_baseline = None;
                (
                    false,
                    json!({
                        "complete": false,
                        "stable_for_ms": 0,
                        "required_stable_ms": stable_ms,
                        "conclusive": false,
                    }),
                )
            } else {
                let unchanged =
                    stable_baseline
                        .as_ref()
                        .is_some_and(|baseline: &DesktopObservation| {
                            baseline.same_observable_state(&observation)
                        });
                if !unchanged {
                    stable_baseline = Some(observation.clone());
                    stable_since = Some(seeddesk_core::clock::behaviour());
                }
                let stable_for =
                    stable_since.map_or(Duration::ZERO, seeddesk_core::clock::behaviour_since);
                let required = stable_duration
                    .context("validated stable observation has no stability duration")?;
                (
                    stable_for >= required,
                    json!({
                        "complete": true,
                        "stable_for_ms": u64::try_from(stable_for.as_millis()).unwrap_or(u64::MAX),
                        "required_stable_ms": stable_ms,
                        "conclusive": true,
                    }),
                )
            }
        } else {
            condition_evidence(
                guest,
                &observation,
                condition,
                selector
                    .as_ref()
                    .expect("the bridge validates non-stable waits with a selector"),
                output,
            )
        };

        if matched {
            return Ok(VmPortalReply::new(
                VmPortalOutcome::Ok,
                format!(
                    "The canonical desktop reached the {} condition after {} ms.",
                    condition.wire(),
                    waited_millis(GUEST_DESKTOP_WAIT, started)
                ),
                json!({
                    "matched": true,
                    "condition": condition.wire(),
                    "selector": selector_value,
                    "output": output,
                    "waited_ms": waited_millis(GUEST_DESKTOP_WAIT, started),
                    "evidence": evidence,
                    "observation": observation_json(guest, &observation),
                }),
            ));
        }
        if GUEST_DESKTOP_WAIT.expired(deadline) {
            return Ok(VmPortalReply::new(
                VmPortalOutcome::TimedOut,
                format!(
                    "The canonical desktop did not reach the {} condition within {timeout_ms} ms; the last observation is included.",
                    condition.wire()
                ),
                json!({
                    "matched": false,
                    "condition": condition.wire(),
                    "selector": selector_value,
                    "output": output,
                    "waited_ms": waited_millis(GUEST_DESKTOP_WAIT, started),
                    "evidence": evidence,
                    "observation": observation_json(guest, &observation),
                }),
            ));
        }
        #[allow(clippy::disallowed_methods)]
        // sleep: exempt the guest's desktop is seen only by asking it over SSH again
        let _ = seeddesk_wait::pause(&seeddesk_wait::Once::after(
            GUEST_DESKTOP_WAIT
                .remaining(deadline)
                .min(DESKTOP_OBSERVATION_POLL),
        ));
        stop.ensure_running("while waiting for canonical desktop state")?;
        observation = read_desktop_observation(guest)?;
    }
}
/// Reads two content-free desktop self-accounting records (not screenshots) and diffs them,
/// distinguishing "application drew nothing" from "display presented nothing".
pub(in super::super) fn measure_fps(
    guest: &Guest,
    application_id: Option<&str>,
    duration_ms: u64,
    stop: &VmRequestStop<'_>,
) -> Result<VmPortalReply> {
    if let Some(identifier) = application_id {
        if !guest.applications.contains_key(identifier) {
            return Ok(VmPortalReply::new(
                VmPortalOutcome::Refused,
                format!("{identifier:?} is not an application this guest can launch."),
                json!({"applications": guest.applications.keys().collect::<Vec<_>>()}),
            ));
        }
    }
    let first = read_guest_snapshot(guest)?;
    super::super::request::wait_while_authorized(stop, Duration::from_millis(duration_ms))?;
    let second = read_guest_snapshot(guest)?;
    measure_fps_from_snapshots(&first, &second, application_id, duration_ms)
}

fn measure_fps_from_snapshots(
    first: &Snapshot,
    second: &Snapshot,
    application_id: Option<&str>,
    duration_ms: u64,
) -> Result<VmPortalReply> {
    ensure!(
        first.run_id == second.run_id,
        "SeedDesk restarted during the passive measurement; no interval delta can be reported"
    );
    ensure!(
        second.sequence > first.sequence,
        "the guest's desktop wrote no new performance record inside {duration_ms} ms; \
         nothing can be reported about an interval that was never measured"
    );
    // The session's own uptime rather than the wall clock: it is monotonic and
    // carries fractions, and a sample of a few seconds measured to the nearest
    // second would report a rate that is wrong by a third.
    let seconds = second.session_uptime_seconds - first.session_uptime_seconds;
    ensure!(
        seconds.is_finite() && seconds > 0.0,
        "the guest performance clock did not advance monotonically"
    );
    let sample_seconds = seconds;
    ensure!(
        first.session.counters.iter().all(|(name, before)| second
            .session
            .counters
            .get(name)
            .is_some_and(|after| after >= before)),
        "the guest session counters reset during the measurement"
    );
    let counter = |name: &str| -> u64 {
        let after = second.session.counters.get(name).copied().unwrap_or(0);
        let before = first.session.counters.get(name).copied().unwrap_or(0);
        after.saturating_sub(before)
    };
    let private_intervals = counter("private_intervals");
    if private_intervals > 0 {
        return Ok(VmPortalReply::new(
            VmPortalOutcome::Refused,
            "The guest's lock screen or an administrator password prompt was up during the \
             measurement, so SeedDesk recorded nothing for that time. Unlock the guest or close \
             the prompt, then measure again.",
            json!({
                "run_id": second.run_id,
                "first_sequence": first.sequence,
                "second_sequence": second.sequence,
                "private_intervals": private_intervals,
            }),
        ));
    }
    let commits = counter("surface_commits");
    let flips = counter("page_flips");
    let queued = counter("frames_queued");
    let over_budget = counter("frames_over_budget");
    let empty = counter("frames_empty");
    let rate = |count: u64| -> f64 {
        if sample_seconds <= 0.0 {
            0.0
        } else {
            (count as f64 / sample_seconds * 100.0).round() / 100.0
        }
    };
    let flip = second.interval.phases.get("page_flip");
    let display = second.graphics.displays.first();
    let process = application_id
        .and_then(|identifier| Some((identifier, second.processes.applications.get(identifier)?)))
        .map(|(identifier, report)| {
            json!({
                "scope": identifier,
                "measurement_scope": "final performance record only",
                "record_sequence": second.sequence,
                "interval_seconds": second.interval_seconds,
                "cpu_percent": report.cpu_percent,
                "resident_kib": report.resident_kib,
                "threads": report.threads,
            })
        });
    let summary = if commits == 0 && flips > 0 {
        format!(
            "Over {sample_seconds:.2} s the guest's clients committed no new content while the \
             display presented {flips} frame(s). Nothing was drawing; the display refreshed \
             normally."
        )
    } else if flips == 0 && commits > 0 {
        format!(
            "Over {sample_seconds:.2} s clients committed {commits} time(s) but the display \
             presented no frame at all."
        )
    } else {
        format!(
            "Over {sample_seconds:.2} s the guest's clients committed {} update(s) per second \
             and its display presented {} frame(s) per second.",
            rate(commits),
            rate(flips)
        )
    };
    Ok(VmPortalReply::new(
        VmPortalOutcome::Ok,
        summary,
        json!({
            "application_id": application_id,
            "requested_duration_ms": duration_ms,
            "sample_duration_ms": (sample_seconds * 1000.0).round() as u64,
            "records": second.sequence - first.sequence,
            "committed": {
                "scope": "every client in the guest session",
                "surface_commits": commits,
                "commit_fps": rate(commits),
            },
            "presented": {
                "scope": "all outputs in the guest session",
                "page_flips": flips,
                "presented_fps": rate(flips),
                "frames_queued": queued,
                "frames_over_budget": over_budget,
                "frames_empty": empty,
            },
            "frametime": flip.map(|phase| json!({
                "measurement_scope": "final performance record only; not the requested measurement interval",
                "record_sequence": second.sequence,
                "interval_seconds": second.interval_seconds,
                "page_flip_count": phase.count,
                "page_flip_mean_ms": phase.mean_ms,
                "page_flip_p50_ms": phase.p50_ms,
                "page_flip_p90_ms": phase.p90_ms,
                "page_flip_p99_ms": phase.p99_ms,
                "page_flip_max_ms": phase.max_ms,
            })),
            "display": display.map(|display| json!({
                "scope": "first output configuration from the final record; counters include all outputs",
                "output": display.output,
                "width": display.width,
                "height": display.height,
                "refresh_hz": (f64::from(display.refresh_mhz) / 1000.0 * 100.0).round() / 100.0,
                "refresh_period_ms": display.refresh_period_ms,
            })),
            "process": process,
        }),
    ))
}

pub(in super::super) fn read_guest_snapshot(guest: &Guest) -> Result<Snapshot> {
    let document = guest.checked_ssh(
        &format!(
            "cat {}",
            shell_quote(&format!("{}/current.json", guest.performance_directory))
        ),
        GUEST_COMMAND_TIMEOUT,
        "read the guest's performance record",
    )?;
    serde_json::from_str(&document).context("decode the guest's performance record")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        vm_bridge::{
            VmObservationCondition, MAX_DISPLAY_INDEX, MAX_OBSERVATION_HANDLE_BYTES,
            MAX_OBSERVATION_WAIT_MS,
        },
        vm_lease::VmAuthority,
    };
    use seeddesk_core::{
        desktop_observation::{DesktopObservation, ObservedWindow, DESKTOP_OBSERVATION_SCHEMA},
        model::Rect,
    };

    use crate::vm_controller::operations::exchange::clipboard_focus_is_restored;
    use crate::vm_controller::operations::exchange::ClipboardFocusBaseline;
    use std::time::Duration;

    fn observed_window(mapped: bool, focused: bool, output: Option<u32>) -> ObservedWindow {
        ObservedWindow {
            id: 9,
            application_id: Some("notepad".to_owned()),
            launch_serial: Some(4),
            client_process: None,
            mapped,
            shown: true,
            focused,
            geometry: Rect {
                x: 10,
                y: 20,
                width: 300,
                height: 200,
            },
            output,
            maximized: false,
            fullscreen: false,
        }
    }

    fn desktop_observation(windows: Vec<ObservedWindow>) -> DesktopObservation {
        DesktopObservation {
            input: None,
            schema: DESKTOP_OBSERVATION_SCHEMA,
            sequence: 1,
            scene_revision: Some(0),
            session_id: "session".to_owned(),
            broker_build_id: "broker".to_owned(),
            desktop_build_id: "desktop".to_owned(),
            launches_total: 0,
            launches_complete: true,
            windows_total: windows.len(),
            windows_complete: true,
            outputs: Vec::new(),
            launches: Vec::new(),
            windows,
        }
    }

    #[test]
    fn clipboard_focus_restoration_requires_the_exact_previous_window() {
        let baseline = ClipboardFocusBaseline {
            session_id: "session".to_owned(),
            focused_window: Some(9),
        };
        assert!(clipboard_focus_is_restored(
            &baseline,
            &desktop_observation(vec![observed_window(true, true, Some(0))])
        ));
        let mut replacement = observed_window(true, true, Some(0));
        replacement.id = 10;
        assert!(!clipboard_focus_is_restored(
            &baseline,
            &desktop_observation(vec![replacement])
        ));

        let no_focus = ClipboardFocusBaseline {
            session_id: "session".to_owned(),
            focused_window: None,
        };
        assert!(clipboard_focus_is_restored(
            &no_focus,
            &desktop_observation(Vec::new())
        ));
    }

    #[test]
    fn canonical_conditions_use_fields_instead_of_pixels_or_timing_guesses() {
        let mapped = observed_window(true, true, Some(1));
        let mapped_windows = [&mapped];
        assert!(condition_matches(
            VmObservationCondition::Mapped,
            &mapped_windows,
            true,
            true,
            None
        ));
        assert!(condition_matches(
            VmObservationCondition::Focused,
            &mapped_windows,
            true,
            true,
            None
        ));
        assert!(condition_matches(
            VmObservationCondition::OnOutput,
            &mapped_windows,
            true,
            true,
            Some(1)
        ));
        assert!(!condition_matches(
            VmObservationCondition::Unmapped,
            &mapped_windows,
            true,
            true,
            None
        ));

        let unmapped = observed_window(false, false, Some(1));
        assert!(condition_matches(
            VmObservationCondition::Unmapped,
            &[&unmapped],
            true,
            true,
            None
        ));
        assert!(condition_matches(
            VmObservationCondition::Unmapped,
            &[],
            true,
            false,
            None
        ));
        assert!(condition_matches(
            VmObservationCondition::Unmapped,
            &[&unmapped],
            false,
            true,
            None
        ));
        assert!(!condition_matches(
            VmObservationCondition::Unmapped,
            &[],
            false,
            false,
            None
        ));
    }

    #[test]
    fn observation_handles_are_fenced_by_grant_incarnation_and_broker_session() {
        let authority = VmAuthority {
            epoch: 12,
            incarnation: 34,
        };
        let handle = observation_handle("window", authority, "session-a", 56);
        assert_eq!(
            parse_observation_handle(authority, "session-a", &handle, "window"),
            Ok(56)
        );
        assert!(parse_observation_handle(
            VmAuthority {
                epoch: 13,
                incarnation: 34,
            },
            "session-a",
            &handle,
            "window"
        )
        .unwrap_err()
        .contains("another VM grant"));
        assert!(parse_observation_handle(authority, "session-b", &handle, "window").is_err());
        assert!(parse_observation_handle(authority, "session-a", &handle, "launch").is_err());
        assert_eq!(
            selector_session_id(&ObservationSelector::Window {
                session_id: "session-a".to_owned(),
                id: 56,
            }),
            Some("session-a")
        );
        assert_eq!(
            selector_session_id(&ObservationSelector::Application("notepad".to_owned())),
            None
        );
    }

    #[test]
    fn the_backend_revalidates_every_semantic_wait_bound() {
        assert_eq!(
            validate_observation_wait_arguments(
                VmObservationCondition::Stable,
                None,
                None,
                None,
                None,
                500,
                Some(500),
            )
            .unwrap(),
            Some(Duration::from_millis(500))
        );
        assert!(validate_observation_wait_arguments(
            VmObservationCondition::Mapped,
            Some("window:1:1:session:1"),
            None,
            Some("notepad"),
            None,
            100,
            None,
        )
        .is_err());
        assert!(validate_observation_wait_arguments(
            VmObservationCondition::OnOutput,
            Some("window:1:1:session:1"),
            None,
            None,
            None,
            100,
            None,
        )
        .is_err());
        assert!(validate_observation_wait_arguments(
            VmObservationCondition::Stable,
            None,
            None,
            None,
            None,
            MAX_OBSERVATION_WAIT_MS + 1,
            None,
        )
        .is_err());
        assert!(validate_observation_wait_arguments(
            VmObservationCondition::Stable,
            None,
            None,
            None,
            None,
            500,
            None,
        )
        .is_err());
        let oversized_handle = "h".repeat(MAX_OBSERVATION_HANDLE_BYTES + 1);
        assert!(validate_observation_wait_arguments(
            VmObservationCondition::Mapped,
            Some(&oversized_handle),
            None,
            None,
            None,
            100,
            None,
        )
        .is_err());
        assert!(validate_observation_wait_arguments(
            VmObservationCondition::OnOutput,
            Some("window:1:1:session:1"),
            None,
            None,
            Some(MAX_DISPLAY_INDEX + 1),
            100,
            None,
        )
        .is_err());
    }

    #[test]
    fn measure_fps_refuses_when_private_intervals_occurred() {
        let base_snapshot = |sequence, uptime, private_intervals| Snapshot {
            schema: seeddesk_core::performance::SNAPSHOT_SCHEMA,
            sequence,
            run_id: "run-1".to_owned(),
            broker_build_id: "broker".to_owned(),
            generation_build_id: "desktop".to_owned(),
            generation_candidate_id: "candidate".to_owned(),
            captured_unix_seconds: 1_800_000_000 + sequence as i64,
            session_uptime_seconds: uptime,
            interval_seconds: 1.0,
            private: private_intervals > 0,
            window_control: Default::default(),
            desktop: Default::default(),
            graphics: Default::default(),
            appearance: None,
            system: Default::default(),
            processes: Default::default(),
            interval: Default::default(),
            session: seeddesk_core::performance::MeasurementReport {
                counters: std::collections::BTreeMap::from([(
                    "private_intervals".to_owned(),
                    private_intervals,
                )]),
                ..Default::default()
            },
            background_io: Default::default(),
        };
        let first = base_snapshot(1, 10.0, 0);
        let second = base_snapshot(2, 11.0, 1);
        let reply = measure_fps_from_snapshots(&first, &second, None, 1000).unwrap();
        assert_eq!(reply.outcome, VmPortalOutcome::Refused);
        assert!(reply
            .summary
            .contains("The guest's lock screen or an administrator password prompt was up"));
        assert_eq!(reply.data["private_intervals"], 1);
    }
}
