//! Bounded fixture and clipboard exchange.

use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use seeddesk_core::desktop_observation::DesktopObservation;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::super::guest::Guest;
use super::super::guest::GUEST_COMMAND_TIMEOUT;
use super::super::input::InputDelivery;
use super::super::process::bounded;
use super::super::process::shell_quote;
use super::super::request::validate_clipboard_mimes;
use super::super::request::VmRequestStop;
use super::inspection::clipboard_environment;
use super::keyboard::{ensure_nothing_is_held, press_qcode, press_qcode_chord};
use super::observation::read_desktop_observation;
use super::observation::DESKTOP_OBSERVATION_POLL;
use super::observation::DESKTOP_OBSERVATION_TIMEOUT;
use super::observation::{waited_millis, GUEST_DESKTOP_WAIT};
use crate::vm_bridge::{
    base64, decode_base64, VmPayloadEncoding, VmPortalOutcome, VmPortalReply, MAX_VM_EXCHANGE_BYTES,
};

pub(in super::super) const GUEST_EXCHANGE_HELPER: &str = "/opt/seeddesk/seeddesk-wayland-probe";
pub(in super::super) const GUEST_CLIPBOARD_STATE: &str = "/run/user/$(id -u)/seeddesk-vm-clipboard";
pub(in super::super) const CLIPBOARD_PROBE_TIMEOUT: Duration = Duration::from_secs(20);
const GUEST_CLIPBOARD_PROBE: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.vm_guest_clipboard_probe");
pub(in super::super) const INTERNAL_CLIPBOARD_FIXTURE: &str = ".seeddesk-clipboard/source";

pub(in super::super) fn fixture_upload_bytes(
    guest: &Guest,
    path: &str,
    bytes: &[u8],
) -> Result<()> {
    ensure!(
        bytes.len() <= MAX_VM_EXCHANGE_BYTES,
        "the fixture exceeds the VM exchange byte limit"
    );
    let command = format!(
        "{GUEST_EXCHANGE_HELPER} --fixture-upload {}",
        shell_quote(path)
    );
    let output = guest.ssh_with_input(&command, bytes, GUEST_COMMAND_TIMEOUT)?;
    ensure!(
        output.status.success(),
        "the guest fixture helper refused the upload: {}",
        bounded(&String::from_utf8_lossy(&output.stderr), 512)
    );
    Ok(())
}

pub(in super::super) fn fixture_download_bytes(
    guest: &Guest,
    path: &str,
    max_bytes: usize,
) -> Result<(Vec<u8>, bool)> {
    ensure!(
        max_bytes <= MAX_VM_EXCHANGE_BYTES,
        "the fixture read exceeds the VM exchange byte limit"
    );
    let read_limit = max_bytes.saturating_add(1);
    let command = format!(
        "{GUEST_EXCHANGE_HELPER} --fixture-download {} {read_limit}",
        shell_quote(path)
    );
    let output = guest.ssh(&command, GUEST_COMMAND_TIMEOUT)?;
    ensure!(
        output.status.success(),
        "the guest fixture helper refused the download: {}",
        bounded(&String::from_utf8_lossy(&output.stderr), 512)
    );
    ensure!(
        output.stdout.len() <= read_limit,
        "the guest fixture helper exceeded its bounded output"
    );
    let truncated = output.stdout.len() > max_bytes;
    let mut bytes = output.stdout;
    bytes.truncate(max_bytes);
    Ok((bytes, truncated))
}

pub(in super::super) fn byte_exchange_data(bytes: &[u8], truncated: bool) -> Value {
    let utf8 = std::str::from_utf8(bytes).ok();
    json!({
        "bytes": bytes.len(),
        "truncated": truncated,
        "data_base64": base64(bytes),
        "text": utf8,
        "encoding": if utf8.is_some() { "utf-8" } else { "binary" },
    })
}

pub(in super::super) fn fixture_upload(
    guest: &Guest,
    path: &str,
    data_base64: &str,
    input_encoding: VmPayloadEncoding,
) -> Result<VmPortalReply> {
    let bytes = decode_base64(data_base64).context("decode the validated fixture payload")?;
    fixture_upload_bytes(guest, path, &bytes)?;
    Ok(VmPortalReply::new(
        VmPortalOutcome::Ok,
        format!(
            "Uploaded a {}-byte fixture inside the disposable guest.",
            bytes.len()
        ),
        json!({
            "path": path,
            "bytes": bytes.len(),
            "input_encoding": input_encoding.wire(),
            "truncated": false,
            "fixture_area": "guest_runtime",
            "transport": "bounded_ssh_stdin_to_jailed_guest_helper",
        }),
    ))
}

pub(in super::super) fn fixture_download(
    guest: &Guest,
    path: &str,
    max_bytes: u32,
) -> Result<VmPortalReply> {
    let (bytes, truncated) = fixture_download_bytes(guest, path, usize::try_from(max_bytes)?)?;
    let mut data = byte_exchange_data(&bytes, truncated);
    data["path"] = json!(path);
    data["max_bytes"] = json!(max_bytes);
    data["fixture_area"] = json!("guest_runtime");
    data["transport"] = json!("bounded_ssh_stdout_from_jailed_guest_helper");
    Ok(VmPortalReply::new(
        VmPortalOutcome::Ok,
        format!(
            "Downloaded {} byte(s) from the disposable guest fixture{}.",
            bytes.len(),
            if truncated {
                " (truncated at the requested bound)"
            } else {
                ""
            }
        ),
        data,
    ))
}
#[derive(Debug)]
enum ClipboardMarker {
    Reached,
    /// The client is gone without publishing it; the tail of its log says
    /// why.
    Exited(String),
}

fn clipboard_log_tail(guest: &Guest, state: &str) -> String {
    guest
        .ssh(
            &format!("tail -c 1024 {state}/log 2>/dev/null || true"),
            Duration::from_secs(5),
        )
        .map_or_else(
            |_| String::new(),
            |output| String::from_utf8_lossy(&output.stdout).trim().to_owned(),
        )
}

fn with_log(log: &str) -> String {
    if log.is_empty() {
        String::new()
    } else {
        format!(": {}", bounded(log, 512))
    }
}

/// Waits for the clipboard client in `state` to publish `marker`, and stops
/// waiting the moment that client is gone: one that exited can publish
/// nothing more, and its log already says why.
fn await_clipboard_marker(
    guest: &Guest,
    state: &str,
    marker: &str,
    stop: &VmRequestStop<'_>,
) -> Result<ClipboardMarker> {
    // Recheck marker after checking pid alive to avoid race if client published and exited in
    // between.
    let command = format!(
        "state={state}; marker={}; \
         if test -f \"$state/$marker\"; then echo reached; \
         elif pid=$(cat \"$state/pid\" 2>/dev/null) && test -n \"$pid\" \
              && kill -0 \"$pid\" 2>/dev/null; then echo waiting; \
         elif test -f \"$state/$marker\"; then echo reached; \
         else echo exited; fi",
        shell_quote(marker)
    );
    let deadline = GUEST_CLIPBOARD_PROBE.deadline(CLIPBOARD_PROBE_TIMEOUT);
    while !GUEST_CLIPBOARD_PROBE.expired(deadline) {
        stop.ensure_running("while the guest clipboard client was working")?;
        if let Ok(output) = guest.ssh(&command, Duration::from_secs(5)) {
            match String::from_utf8_lossy(&output.stdout).trim() {
                "reached" => return Ok(ClipboardMarker::Reached),
                "exited" => return Ok(ClipboardMarker::Exited(clipboard_log_tail(guest, state))),
                _ => {}
            }
        }
        #[allow(clippy::disallowed_methods)]
        // sleep: exempt the guest's clipboard client is seen only by asking the guest over
        // SSH again
        let _ = seeddesk_wait::pause(&seeddesk_wait::Once::after(Duration::from_millis(100)));
    }
    bail!(
        "the guest clipboard client did not reach {marker:?} in time{}",
        with_log(&clipboard_log_tail(guest, state))
    )
}

pub(in super::super) fn wait_for_clipboard_marker(
    guest: &Guest,
    state: &str,
    marker: &str,
    stop: &VmRequestStop<'_>,
) -> Result<()> {
    match await_clipboard_marker(guest, state, marker, stop)? {
        ClipboardMarker::Reached => Ok(()),
        ClipboardMarker::Exited(log) => bail!(
            "the guest clipboard client exited before it reached {marker:?}{}",
            with_log(&log)
        ),
    }
}

/// How the guest's clipboard client came to hold the keyboard, which a
/// selection is offered only to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) enum KeyboardHandover {
    /// The desktop gave its window the keyboard as it arrived, because no
    /// other window held it.
    Arrival,
    /// Another window held the keyboard, so the desktop only marked the
    /// client's window for attention behind it, and one Alt+Tab walked the
    /// keyboard there.
    Switcher,
}

impl KeyboardHandover {
    pub(in super::super) const fn wire(self) -> &'static str {
        match self {
            Self::Arrival => "arrival",
            Self::Switcher => "switcher",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(in super::super) enum ClipboardClientWindow {
    /// Not listed as drawn yet.
    Waiting,
    Focused,
    /// Drawn without the keyboard, which `holder` kept.
    Declined {
        holder: Option<u64>,
    },
}

pub(in super::super) fn clipboard_client_window(
    observation: &DesktopObservation,
    pid: u32,
) -> ClipboardClientWindow {
    let Some(window) = observation.windows.iter().find(|window| {
        window.mapped
            && window
                .client_process
                .as_ref()
                .is_some_and(|process| process.pid == pid)
    }) else {
        return ClipboardClientWindow::Waiting;
    };
    if window.focused {
        return ClipboardClientWindow::Focused;
    }
    ClipboardClientWindow::Declined {
        holder: observation
            .windows
            .iter()
            .find(|window| window.focused)
            .map(|window| window.id),
    }
}

fn clipboard_marker_present(guest: &Guest, state: &str, marker: &str) -> bool {
    guest
        .ssh(
            &format!("test -f {state}/{}", shell_quote(marker)),
            Duration::from_secs(5),
        )
        .is_ok_and(|output| output.status.success())
}

fn clipboard_client_pid(guest: &Guest, state: &str) -> Result<u32> {
    guest
        .checked_ssh(
            &format!("cat {state}/pid"),
            GUEST_COMMAND_TIMEOUT,
            "read the guest clipboard client's process",
        )?
        .trim()
        .parse()
        .context("the guest clipboard client's process identity is not a number")
}

/// Wayland offers selections only to focused client; SSH-launched clients behind an active window
/// need Alt+Tab.
pub(in super::super) fn hand_the_keyboard_to_the_clipboard_client(
    guest: &mut Guest,
    state: &str,
    stop: &VmRequestStop<'_>,
    delivery: &mut InputDelivery,
) -> Result<KeyboardHandover> {
    wait_for_clipboard_marker(guest, state, "mapped", stop)?;
    let pid = clipboard_client_pid(guest, state)?;
    let deadline = GUEST_CLIPBOARD_PROBE.deadline(CLIPBOARD_PROBE_TIMEOUT);
    let holder = loop {
        stop.ensure_running("while the guest clipboard client's window was arriving")?;
        // Check focused marker before window list: fast reader may focus, read, and exit before
        // appearing.
        if clipboard_marker_present(guest, state, "focused") {
            return Ok(KeyboardHandover::Arrival);
        }
        match clipboard_client_window(&read_desktop_observation(guest)?, pid) {
            ClipboardClientWindow::Focused => {
                wait_for_clipboard_marker(guest, state, "focused", stop)?;
                return Ok(KeyboardHandover::Arrival);
            }
            ClipboardClientWindow::Declined { .. }
                if clipboard_marker_present(guest, state, "focused") =>
            {
                return Ok(KeyboardHandover::Arrival);
            }
            ClipboardClientWindow::Declined { holder } => break holder,
            ClipboardClientWindow::Waiting => {}
        }
        ensure!(
            !GUEST_CLIPBOARD_PROBE.expired(deadline),
            "the desktop's window list never showed the guest clipboard client's window drawn"
        );
        #[allow(clippy::disallowed_methods)]
        // sleep: exempt the guest's windows are seen only by asking it over SSH again
        let _ = seeddesk_wait::pause(&seeddesk_wait::Once::after(DESKTOP_OBSERVATION_POLL));
    };
    ensure_nothing_is_held(guest)?;
    press_qcode_chord(
        guest,
        &["alt", "tab"],
        Duration::from_millis(60),
        Some(stop),
        delivery,
    )?;
    wait_for_clipboard_marker(guest, state, "focused", stop).map_err(|error| {
        delivery.downstream_failure(error.context(format!(
            "SeedDesk gave the guest clipboard client's window no keyboard while {} held it, \
             and Alt+Tab did not walk the keyboard to it",
            holder.map_or_else(|| "no window".to_owned(), |id| format!("window {id}"))
        )))
    })?;
    Ok(KeyboardHandover::Switcher)
}

#[derive(Debug)]
pub(in super::super) struct ClipboardFocusBaseline {
    pub(in super::super) session_id: String,
    pub(in super::super) focused_window: Option<u64>,
}

pub(in super::super) fn clipboard_focus_is_restored(
    baseline: &ClipboardFocusBaseline,
    observation: &DesktopObservation,
) -> bool {
    baseline.focused_window.map_or_else(
        || observation.windows_complete && observation.windows.iter().all(|window| !window.focused),
        |focused| {
            observation
                .windows
                .iter()
                .any(|window| window.id == focused && window.focused)
        },
    )
}

pub(in super::super) fn clipboard_focus_baseline(guest: &Guest) -> Result<ClipboardFocusBaseline> {
    let observation = read_desktop_observation(guest)?;
    ensure!(
        observation.windows_complete,
        "the canonical window list is incomplete, so clipboard focus restoration cannot be proved"
    );
    let focused = observation
        .windows
        .iter()
        .filter(|window| window.focused)
        .map(|window| window.id)
        .collect::<Vec<_>>();
    ensure!(
        focused.len() <= 1,
        "the canonical desktop reports more than one focused window"
    );
    Ok(ClipboardFocusBaseline {
        session_id: observation.session_id,
        focused_window: focused.first().copied(),
    })
}

pub(in super::super) fn wait_for_clipboard_focus_restoration(
    guest: &Guest,
    baseline: &ClipboardFocusBaseline,
    stop: &VmRequestStop<'_>,
) -> Result<u64> {
    let started = GUEST_DESKTOP_WAIT.now();
    let deadline = started + DESKTOP_OBSERVATION_TIMEOUT;
    loop {
        stop.ensure_running("while clipboard focus was being restored")?;
        let observation = read_desktop_observation(guest)?;
        ensure!(
            observation.session_id == baseline.session_id,
            "SeedDesk restarted while clipboard focus was being restored"
        );
        if clipboard_focus_is_restored(baseline, &observation) {
            return Ok(waited_millis(GUEST_DESKTOP_WAIT, started));
        }
        ensure!(
            !GUEST_DESKTOP_WAIT.expired(deadline),
            "the clipboard helper withdrew, but the previously focused guest window was not restored"
        );
        #[allow(clippy::disallowed_methods)]
        // sleep: exempt the guest's window focus is seen only by asking it over SSH again
        let _ = seeddesk_wait::pause(&seeddesk_wait::Once::after(
            GUEST_DESKTOP_WAIT
                .remaining(deadline)
                .min(DESKTOP_OBSERVATION_POLL),
        ));
    }
}

pub(in super::super) fn activate_clipboard_source(
    guest: &mut Guest,
    stop: &VmRequestStop<'_>,
    delivery: &mut InputDelivery,
) -> Result<KeyboardHandover> {
    let handover =
        hand_the_keyboard_to_the_clipboard_client(guest, GUEST_CLIPBOARD_STATE, stop, delivery)?;
    press_qcode(
        guest,
        "f12",
        Duration::from_millis(30),
        Some(stop),
        delivery,
    )?;
    wait_for_clipboard_marker(guest, GUEST_CLIPBOARD_STATE, "selected", stop)
        .map_err(|error| delivery.downstream_failure(error))?;
    Ok(handover)
}

/// Ends the clipboard client in `state` started in `mode`, if one still
/// runs, and leaves `$state` naming that directory for the rest of the
/// command.
fn stop_clipboard_client_command(state: &str, mode: &str) -> String {
    format!(
        "state={state}; helper={GUEST_EXCHANGE_HELPER}; \
         if test -f \"$state/pid\"; then pid=$(cat \"$state/pid\"); \
           case $pid in ''|*[!0-9]*) ;; *) \
             mode=$(tr '\\0' '\\n' <\"/proc/$pid/cmdline\" 2>/dev/null | sed -n '2p'); \
             if test \"$mode\" = {mode} \
                && test \"/proc/$pid/exe\" -ef \"$helper\"; then \
               kill \"$pid\" 2>/dev/null || true; \
               python3 -c 'import os, select, sys; \
                 select.select([os.pidfd_open(int(sys.argv[1]))], [], [], 1)' \
                 \"$pid\" 2>/dev/null || true; \
               if test \"/proc/$pid/exe\" -ef \"$helper\"; then \
                 kill -KILL \"$pid\" 2>/dev/null || true; \
               fi; \
             fi ;; \
           esac; \
         fi"
    )
}

pub(in super::super) fn stop_clipboard_source_command() -> String {
    stop_clipboard_client_command(GUEST_CLIPBOARD_STATE, "--clipboard-write")
}

fn stop_clipboard_reader_command() -> String {
    stop_clipboard_client_command(GUEST_CLIPBOARD_READ_STATE, "--clipboard-read")
}

pub(in super::super) fn clipboard_write(
    guest: &mut Guest,
    mime_type: &str,
    data_base64: &str,
    input_encoding: VmPayloadEncoding,
    stop: &VmRequestStop<'_>,
) -> Result<VmPortalReply> {
    let focus = clipboard_focus_baseline(guest)?;
    let bytes = decode_base64(data_base64).context("decode the validated clipboard payload")?;
    fixture_upload_bytes(guest, INTERNAL_CLIPBOARD_FIXTURE, &bytes)?;
    let environment = clipboard_environment(guest)?;
    let stop_previous = stop_clipboard_source_command();
    let command = format!(
        "{stop_previous}; \
         rm -rf \"$state\"; install -d -m 0700 \"$state\"; \
         {environment} setsid {GUEST_EXCHANGE_HELPER} --clipboard-write \
           {} --fixture-path {} --state-directory \"$state\" \
           </dev/null >\"$state/log\" 2>&1 & # atomic-write: exempt the helper's live log, tailed only for diagnostics\n\
         printf '%s\\n' $! >\"$state/pid\"", // atomic-write: exempt read only by a later SSH command's stop, after this one returned
        shell_quote(mime_type),
        shell_quote(INTERNAL_CLIPBOARD_FIXTURE),
    );
    guest.checked_ssh(
        &command,
        GUEST_COMMAND_TIMEOUT,
        "start the guest clipboard source",
    )?;
    let mut delivery = InputDelivery::default();
    let handover = match activate_clipboard_source(guest, stop, &mut delivery) {
        Ok(handover) => handover,
        Err(error) => {
            let _ = guest.ssh(&stop_clipboard_source_command(), Duration::from_secs(5));
            return Err(error);
        }
    };
    let focus_restore_ms = wait_for_clipboard_focus_restoration(guest, &focus, stop)
        .map_err(|error| delivery.downstream_failure(error))?;
    Ok(VmPortalReply::new(
        VmPortalOutcome::Ok,
        format!(
            "The guest clipboard now offers {} byte(s) as {mime_type} through Wayland.",
            bytes.len()
        ),
        json!({
            "mime_type": mime_type,
            "bytes": bytes.len(),
            "input_encoding": input_encoding.wire(),
            "truncated": false,
            "transport": "wayland_data_device",
            "host_clipboard_accessed": false,
            "keyboard_handover": handover.wire(),
            "focus_restored": true,
            "focus_restore_ms": focus_restore_ms,
            "input_delivery": delivery.fields(),
        }),
    ))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct ClipboardReadReport {
    pub(in super::super) mime_type: String,
    pub(in super::super) offered_mime_types: Vec<String>,
    pub(in super::super) data_base64: String,
    pub(in super::super) truncated: bool,
}

/// Mirrors ReadEvidence in the guest helper. Unknown and missing fields are tolerated because the
/// booted runtime helper and this controller may differ in version.
#[derive(Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub(in super::super) struct ClipboardReadEvidence {
    pub(in super::super) keyboard: bool,
    pub(in super::super) data_device: bool,
    pub(in super::super) mapped: bool,
    pub(in super::super) keyboard_enters: u32,
    pub(in super::super) focused: bool,
    pub(in super::super) selection_events: u32,
    pub(in super::super) selection_offers: u32,
    pub(in super::super) clipboard_empty: bool,
    pub(in super::super) offered_mime_types: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub(in super::super) struct ClipboardReadResult {
    pub(in super::super) report: Option<ClipboardReadReport>,
    pub(in super::super) failure: Option<String>,
    #[serde(default)]
    pub(in super::super) evidence: ClipboardReadEvidence,
}

/// The most a read's evidence may name, as the guest helper bounds it.
const MAX_EVIDENCE_MIME_TYPES: usize = 16;
const MAX_EVIDENCE_MIME_BYTES: usize = 128;

pub(in super::super) fn decode_clipboard_read_result(bytes: &[u8]) -> Result<ClipboardReadResult> {
    ensure!(
        bytes.len() <= MAX_CLIPBOARD_RESULT_BYTES,
        "the guest clipboard result exceeds its byte limit"
    );
    let result: ClipboardReadResult =
        serde_json::from_slice(bytes).context("decode the guest clipboard result")?;
    let offered = &result.evidence.offered_mime_types;
    ensure!(
        offered.len() <= MAX_EVIDENCE_MIME_TYPES
            && offered.iter().all(|mime| {
                mime.len() <= MAX_EVIDENCE_MIME_BYTES && !mime.chars().any(char::is_control)
            }),
        "the guest clipboard evidence exceeds its bounds"
    );
    ensure!(
        result.report.is_some() != result.failure.is_some(),
        "the guest clipboard result must carry exactly one of a report and a failure"
    );
    Ok(result)
}

/// Separate dir from write state because a write source may still be serving when a read starts.
pub(in super::super) const GUEST_CLIPBOARD_READ_STATE: &str =
    "/run/user/$(id -u)/seeddesk-vm-clipboard-read";
/// The most a read's result may be: a full payload in Base64, the names its
/// offer carried, and the evidence, with room to spare.
const MAX_CLIPBOARD_RESULT_BYTES: usize = 64 * 1024;
/// What a guest helper from before the keyboard handover says to the
/// argument that asks it to publish its read.
const PRE_HANDOVER_READ_REFUSAL: &str = "unexpected clipboard-read argument \"--state-directory\"";

pub(in super::super) fn clipboard_read(
    guest: &mut Guest,
    mime_types: &[String],
    max_bytes: u32,
    stop: &VmRequestStop<'_>,
) -> Result<VmPortalReply> {
    let focus = clipboard_focus_baseline(guest)?;
    let environment = clipboard_environment(guest)?;
    let requested = mime_types
        .iter()
        .map(|mime| format!(" --mime-type {}", shell_quote(mime)))
        .collect::<String>();
    let stop_previous = stop_clipboard_reader_command();
    let command = format!(
        "{stop_previous}; \
         rm -rf \"$state\"; install -d -m 0700 \"$state\"; \
         {environment} setsid {GUEST_EXCHANGE_HELPER} --clipboard-read \
           --max-bytes {max_bytes}{requested} --state-directory \"$state\" \
           </dev/null >\"$state/log\" 2>&1 & # atomic-write: exempt the helper's live log, tailed only for diagnostics\n\
         printf '%s\\n' $! >\"$state/pid\"" // atomic-write: exempt read only by a later SSH command's stop, after this one returned
    );
    guest.checked_ssh(
        &command,
        GUEST_COMMAND_TIMEOUT,
        "start the guest clipboard reader",
    )?;
    if let ClipboardMarker::Exited(log) =
        await_clipboard_marker(guest, GUEST_CLIPBOARD_READ_STATE, "mapped", stop)?
    {
        if log.contains(PRE_HANDOVER_READ_REFUSAL) {
            return clipboard_read_without_handover(guest, mime_types, max_bytes, &focus, stop);
        }
        bail!(
            "the guest clipboard reader exited before its window drew{}",
            with_log(&log)
        );
    }
    let mut delivery = InputDelivery::default();
    let read = hand_the_keyboard_to_the_clipboard_client(
        guest,
        GUEST_CLIPBOARD_READ_STATE,
        stop,
        &mut delivery,
    )
    .and_then(|handover| Ok((handover, collect_clipboard_read(guest, stop)?)));
    let _ = guest.ssh(&stop_clipboard_reader_command(), Duration::from_secs(5));
    let (handover, result) = read?;
    let focus_restore_ms = wait_for_clipboard_focus_restoration(guest, &focus, stop)
        .map_err(|error| delivery.downstream_failure(error))?;
    let evidence = serde_json::to_value(&result.evidence)?;
    let report = match (result.report, result.failure) {
        (Some(report), None) => report,
        (_, failure) => {
            let failure = failure.unwrap_or_default();
            return Ok(VmPortalReply::new(
                VmPortalOutcome::Refused,
                format!(
                    "The guest clipboard client could not read any requested MIME type: {}",
                    bounded(&failure, 384)
                ),
                json!({
                    "requested_mime_types": mime_types,
                    "detail": bounded(&failure, 512),
                    "keyboard_handover": handover.wire(),
                    "evidence": evidence,
                    "transport": "wayland_data_device",
                    "host_clipboard_accessed": false,
                    "focus_restored": true,
                    "focus_restore_ms": focus_restore_ms,
                    "input_delivery": delivery.fields(),
                }),
            ));
        }
    };
    let mut reply = clipboard_read_reply(report, mime_types, max_bytes, focus_restore_ms)?;
    reply.data["keyboard_handover"] = json!(handover.wire());
    reply.data["input_delivery"] = delivery.fields();
    Ok(reply)
}

/// Waits for the watched read to end and takes what it left behind. A read
/// ends by itself within its own deadline, publishing why when it found
/// nothing.
fn collect_clipboard_read(guest: &Guest, stop: &VmRequestStop<'_>) -> Result<ClipboardReadResult> {
    if let ClipboardMarker::Exited(log) =
        await_clipboard_marker(guest, GUEST_CLIPBOARD_READ_STATE, "result.json", stop)?
    {
        bail!(
            "the guest clipboard reader exited without a result{}",
            with_log(&log)
        );
    }
    let output = guest.ssh(
        &format!(
            "head -c {} {GUEST_CLIPBOARD_READ_STATE}/result.json",
            MAX_CLIPBOARD_RESULT_BYTES.saturating_add(1)
        ),
        GUEST_COMMAND_TIMEOUT,
    )?;
    ensure!(
        output.status.success(),
        "read the guest clipboard result: {}",
        bounded(&String::from_utf8_lossy(&output.stderr), 512)
    );
    decode_clipboard_read_result(&output.stdout)
}

/// Fallback for older runtime baselines without --state-directory or keyboard handover.
fn clipboard_read_without_handover(
    guest: &Guest,
    mime_types: &[String],
    max_bytes: u32,
    focus: &ClipboardFocusBaseline,
    stop: &VmRequestStop<'_>,
) -> Result<VmPortalReply> {
    let environment = clipboard_environment(guest)?;
    let requested = mime_types
        .iter()
        .map(|mime| format!(" --mime-type {}", shell_quote(mime)))
        .collect::<String>();
    let command = format!(
        "{environment} timeout {} {GUEST_EXCHANGE_HELPER} --clipboard-read \
         --max-bytes {max_bytes}{requested}",
        CLIPBOARD_PROBE_TIMEOUT.as_secs()
    );
    let output = guest.ssh(&command, CLIPBOARD_PROBE_TIMEOUT + Duration::from_secs(5))?;
    let focus_restore_ms = wait_for_clipboard_focus_restoration(guest, focus, stop)?;
    if !output.status.success() {
        return Ok(VmPortalReply::new(
            VmPortalOutcome::Refused,
            "The focused guest clipboard client could not read any requested MIME type. \
             This guest's clipboard helper predates the keyboard handover, so it reads \
             only while no other window holds the keyboard.",
            json!({
                "requested_mime_types": mime_types,
                "detail": bounded(&String::from_utf8_lossy(&output.stderr), 512),
                "keyboard_handover": "unsupported_by_guest_helper",
                "transport": "wayland_data_device",
                "host_clipboard_accessed": false,
                "focus_restored": true,
                "focus_restore_ms": focus_restore_ms,
            }),
        ));
    }
    let report: ClipboardReadReport =
        serde_json::from_slice(&output.stdout).context("decode the guest clipboard answer")?;
    let mut reply = clipboard_read_reply(report, mime_types, max_bytes, focus_restore_ms)?;
    reply.data["keyboard_handover"] = json!("unsupported_by_guest_helper");
    Ok(reply)
}

fn clipboard_read_reply(
    report: ClipboardReadReport,
    mime_types: &[String],
    max_bytes: u32,
    focus_restore_ms: u64,
) -> Result<VmPortalReply> {
    validate_clipboard_mimes(&report.offered_mime_types)?;
    ensure!(
        mime_types.contains(&report.mime_type),
        "the guest clipboard returned an unrequested MIME type"
    );
    let bytes = decode_base64(&report.data_base64).context("decode the guest clipboard bytes")?;
    ensure!(
        base64(&bytes) == report.data_base64,
        "the guest clipboard returned non-canonical Base64"
    );
    ensure!(
        bytes.len() <= usize::try_from(max_bytes)?,
        "the guest clipboard exceeded the requested byte limit"
    );
    let mut data = byte_exchange_data(&bytes, report.truncated);
    data["mime_type"] = json!(report.mime_type);
    data["offered_mime_types"] = json!(report.offered_mime_types);
    data["requested_mime_types"] = json!(mime_types);
    data["max_bytes"] = json!(max_bytes);
    data["transport"] = json!("wayland_data_device");
    data["host_clipboard_accessed"] = json!(false);
    data["focus_restored"] = json!(true);
    data["focus_restore_ms"] = json!(focus_restore_ms);
    Ok(VmPortalReply::new(
        VmPortalOutcome::Ok,
        format!(
            "Read {} byte(s) from the guest clipboard as {}{}.",
            bytes.len(),
            data["mime_type"]
                .as_str()
                .unwrap_or("the selected MIME type"),
            if report.truncated {
                " (truncated at the requested bound)"
            } else {
                ""
            }
        ),
        data,
    ))
}

#[cfg(test)]
mod tests {
    use seeddesk_core::{
        desktop_observation::{
            DesktopObservation, ObservedProcess, ObservedWindow, DESKTOP_OBSERVATION_SCHEMA,
        },
        model::Rect,
    };
    use serde_json::json;

    use super::{
        clipboard_client_window, decode_clipboard_read_result, ClipboardClientWindow,
        MAX_CLIPBOARD_RESULT_BYTES,
    };

    fn window(id: u64, pid: Option<u32>, mapped: bool, focused: bool) -> ObservedWindow {
        ObservedWindow {
            id,
            application_id: None,
            launch_serial: None,
            client_process: pid.map(|pid| ObservedProcess {
                pid,
                start_ticks: 1,
            }),
            mapped,
            shown: true,
            focused,
            geometry: Rect {
                x: 0,
                y: 0,
                width: 160,
                height: 80,
            },
            output: Some(0),
            maximized: false,
            fullscreen: false,
        }
    }

    fn observation(windows: Vec<ObservedWindow>) -> DesktopObservation {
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

    /// Tests finding the clipboard window by PID only once drawn (when desktop keyboard focus is
    /// decided) and reporting the maximized Calculator as the focus holder when declined.
    #[test]
    fn the_clipboard_clients_window_is_found_by_its_process_once_it_has_drawn() {
        let calculator = window(3, Some(40), true, true);
        assert_eq!(
            clipboard_client_window(&observation(vec![calculator.clone()]), 77),
            ClipboardClientWindow::Waiting
        );
        assert_eq!(
            clipboard_client_window(
                &observation(vec![calculator.clone(), window(5, Some(77), false, false)]),
                77
            ),
            ClipboardClientWindow::Waiting,
            "a window that has not drawn has no decision to read yet"
        );
        assert_eq!(
            clipboard_client_window(
                &observation(vec![calculator.clone(), window(5, Some(77), true, false)]),
                77
            ),
            ClipboardClientWindow::Declined { holder: Some(3) }
        );
        assert_eq!(
            clipboard_client_window(
                &observation(vec![
                    window(3, Some(40), true, false),
                    window(5, Some(77), true, true)
                ]),
                77
            ),
            ClipboardClientWindow::Focused
        );
        assert_eq!(
            clipboard_client_window(&observation(vec![window(5, Some(77), true, false)]), 77),
            ClipboardClientWindow::Declined { holder: None }
        );
        assert_eq!(
            clipboard_client_window(&observation(vec![window(5, None, true, true)]), 77),
            ClipboardClientWindow::Waiting,
            "a window whose process the broker cannot name is nobody's"
        );
    }

    /// What the guest helper's read leaves behind (`ReadResult` and
    /// `ReadEvidence` in `tests/vm/clipboard_probe.rs`) is decoded with its
    /// evidence, and holds exactly one of a report and a failure.
    #[test]
    fn a_watched_reads_result_carries_its_evidence_and_one_outcome() {
        let failed = json!({
            "report": null,
            "failure": "clipboard read timed out before a requested offer arrived: its window \
                        never held the keyboard",
            "evidence": {
                "keyboard": true,
                "data_device": true,
                "mapped": true,
                "keyboard_enters": 0,
                "focused": false,
                "selection_events": 0,
                "selection_offers": 0,
                "clipboard_empty": false,
                "offered_mime_types": [],
            },
        });
        let result = decode_clipboard_read_result(failed.to_string().as_bytes()).unwrap();
        assert!(result.report.is_none());
        assert!(result.failure.unwrap().contains("never held the keyboard"));
        assert!(result.evidence.mapped && result.evidence.keyboard_enters == 0);

        let read = json!({
            "report": {
                "mime_type": "text/plain;charset=utf-8",
                "offered_mime_types": ["text/plain;charset=utf-8", "text/plain"],
                "data_base64": "My40OTg1NjE2OTkzMw==",
                "truncated": false,
            },
            "failure": null,
            "evidence": {
                "keyboard_enters": 1,
                "selection_events": 1,
                "selection_offers": 1,
                "offered_mime_types": ["text/plain;charset=utf-8", "text/plain", "UTF8_STRING"],
                "a_later_helper_field": 7,
            },
        });
        let result = decode_clipboard_read_result(read.to_string().as_bytes()).unwrap();
        assert_eq!(result.report.unwrap().mime_type, "text/plain;charset=utf-8");
        assert_eq!(result.evidence.offered_mime_types.len(), 3);
        assert!(
            !result.evidence.mapped,
            "a field a helper did not write is absent, not invented"
        );

        for refused in [
            json!({"report": null, "failure": null, "evidence": {}}),
            json!({
                "report": read["report"],
                "failure": "both",
                "evidence": {},
            }),
            json!({
                "report": null,
                "failure": "why",
                "evidence": {"offered_mime_types": ["text/\nplain"]},
            }),
            json!({
                "report": null,
                "failure": "why",
                "evidence": {"offered_mime_types": vec!["x"; 17]},
            }),
            json!({
                "report": null,
                "failure": "why",
                "evidence": {"offered_mime_types": ["x".repeat(129)]},
            }),
        ] {
            assert!(
                decode_clipboard_read_result(refused.to_string().as_bytes()).is_err(),
                "{refused}"
            );
        }
        assert!(decode_clipboard_read_result(&vec![b' '; MAX_CLIPBOARD_RESULT_BYTES + 1]).is_err());
    }
}
