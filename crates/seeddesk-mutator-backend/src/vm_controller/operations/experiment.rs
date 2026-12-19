//! Armed observation beside the existing serial action queue, and portable replay.

use super::super::{
    display::ScreenCapture,
    guest::Guest,
    process::{run_with_input_timeout_capture_or_stop, shell_quote},
    request::{execute_vm_request, VmRequestStop, VM_EXPERIMENT_BUDGET},
};
use crate::{
    vm_bridge::{base64, VmPortalOutcome, VmPortalReply, VmToolRequest},
    vm_experiment::{CaptureSpec, Experiment, ExperimentStep},
};
use anyhow::{ensure, Context, Result};
use seeddesk_core::performance::Snapshot;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    process::Command,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

const MAX_EVENTS: usize = 96;
const MAX_EVIDENCE_BYTES: usize = 2 * 1024 * 1024;
const MAX_FRAMES: usize = 16;
const SAMPLE_TIMEOUT: Duration = Duration::from_secs(4);

fn millis(origin: Instant) -> u64 {
    u64::try_from(seeddesk_core::clock::behaviour_since(origin).as_millis()).unwrap_or(u64::MAX)
}

struct Observer {
    ssh_args: Vec<std::ffi::OsString>,
    screen: Option<ScreenCapture>,
    lease: Arc<AtomicBool>,
}

struct Sample {
    start_ms: i64,
    end_ms: i64,
    value: Value,
}

impl Observer {
    fn new(guest: &Guest, frames: bool) -> Self {
        let script = include_str!("experiment_sample.py");
        let command = format!(
            "timeout --kill-after=1s 3s python3 -c {} {}",
            shell_quote(script),
            shell_quote(&guest.performance_directory)
        );
        Self {
            ssh_args: guest
                .ssh_invocation(&command)
                .get_args()
                .map(std::ffi::OsStr::to_owned)
                .collect(),
            screen: frames.then(|| guest.screen_capture()),
            lease: Arc::clone(&guest.lease_stop),
        }
    }

    fn sample(&self, origin: Instant, cancel: &AtomicBool) -> Sample {
        let start_ms = millis(origin) as i64;
        let mut command = Command::new("ssh");
        command.args(&self.ssh_args);
        let result = run_with_input_timeout_capture_or_stop(
            command,
            &[],
            SAMPLE_TIMEOUT,
            "sample guest performance and canonical state",
            512 * 1024,
            1024,
            Some(VmRequestStop {
                deadline: None,
                lease: &self.lease,
                call: Some(cancel),
            }),
        );
        let value = match result {
            Ok(result) if result.output.status.success() && !result.stdout_truncated => {
                serde_json::from_slice(&result.output.stdout)
                    .unwrap_or_else(|_| json!({"collection_error":"invalid observation"}))
            }
            _ => {
                json!({"collection_error":"observation unavailable, cancelled, timed out or too large"})
            }
        };
        Sample {
            start_ms,
            end_ms: millis(origin) as i64,
            value,
        }
    }
}

pub(in super::super) struct InteractionCapture {
    spec: CaptureSpec,
    origin: Option<Instant>,
    worker: Option<seeddesk_wait::Thread<Collected>>,
    cancel: Arc<AtomicBool>,
    events: std::sync::Mutex<Vec<Value>>,
    dropped_events: std::sync::atomic::AtomicUsize,
}

struct Collected {
    samples: Vec<Sample>,
    frames: Vec<(i64, super::media::ScreenRecordingFrame)>,
    frame_cost_ms: u64,
    dropped_slots: usize,
    truncated: bool,
    end_ms: u64,
}

impl Drop for InteractionCapture {
    fn drop(&mut self) {
        self.cancel_and_join();
    }
}

impl InteractionCapture {
    fn new(spec: CaptureSpec) -> Self {
        Self {
            spec,
            origin: None,
            worker: None,
            cancel: Arc::new(AtomicBool::new(false)),
            events: std::sync::Mutex::new(Vec::new()),
            dropped_events: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    fn trigger(&mut self, observer: Observer) -> Result<()> {
        if self.origin.is_some() {
            return Ok(());
        }
        let baseline_started = seeddesk_core::clock::behaviour();
        // Baseline acquisition must not consume the interval before input can run.
        let mut first = observer.sample(baseline_started, &self.cancel);
        let frame_started = seeddesk_core::clock::behaviour();
        let first_frame = observer
            .screen
            .as_ref()
            .map(|screen| screen.frame(self.spec.output, baseline_started))
            .transpose()?;
        let frame_cost_ms = if observer.screen.is_some() {
            millis(frame_started)
        } else {
            0
        };
        let baseline_ms = millis(baseline_started) as i64;
        first.start_ms -= baseline_ms;
        first.end_ms -= baseline_ms;
        let first_frame = first_frame.map(|frame| (frame.captured_ms as i64 - baseline_ms, frame));
        let origin = seeddesk_core::clock::behaviour();
        let spec = self.spec.clone();
        let cancel = Arc::clone(&self.cancel);
        self.worker = Some(
            seeddesk_wait::spawn(
                std::thread::Builder::new().name("mutator-vm-interaction-capture".to_owned()),
                move || {
                    collect(
                        observer,
                        spec,
                        origin,
                        first,
                        first_frame,
                        frame_cost_ms,
                        &cancel,
                    )
                },
            )
            .context("start interaction observer")?,
        );
        self.origin = Some(origin);
        Ok(())
    }

    fn cancel_and_join(&mut self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }

    pub(in super::super) fn offset(&self) -> Option<u64> {
        self.origin.map(millis)
    }

    pub(in super::super) fn receipt(
        &self,
        tool: &str,
        call: Option<&str>,
        start_ms: u64,
        reply: &VmPortalReply,
    ) {
        let mut events = self
            .events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if events.len() >= MAX_EVENTS {
            self.dropped_events.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let end_ms = self.offset().unwrap_or(start_ms);
        let data = if reply.data.to_string().len() <= 8192 {
            reply.data.clone()
        } else {
            let mut reduced = json!({"omitted":"full receipt evidence exceeded 8192 bytes"});
            for key in [
                "input_delivery",
                "matched",
                "selector",
                "matches",
                "handle",
                "observation",
            ] {
                if let Some(value) = reply.data.get(key) {
                    if reduced.to_string().len() + value.to_string().len() < 8000 {
                        reduced[key] = value.clone();
                    }
                }
            }
            reduced
        };
        events.push(json!({"tool":tool,"call_id":call,"start_ms":start_ms,"end_ms":end_ms,
            "outcome":reply.outcome.wire(),"data":data,
            "within_requested_interval":start_ms < self.spec.duration_ms && end_ms <= self.spec.duration_ms}));
    }
}

fn collect(
    observer: Observer,
    spec: CaptureSpec,
    origin: Instant,
    first: Sample,
    first_frame: Option<(i64, super::media::ScreenRecordingFrame)>,
    frame_cost_ms: u64,
    cancel: &AtomicBool,
) -> Collected {
    let mut bytes = first.value.to_string().len();
    let mut result = Collected {
        samples: vec![first],
        frames: first_frame.into_iter().collect(),
        frame_cost_ms,
        dropped_slots: 0,
        truncated: false,
        end_ms: 0,
    };
    let mut slot = 1;
    let mut next_frame = if result.frames.is_empty() {
        0
    } else {
        spec.duration_ms.div_ceil(MAX_FRAMES as u64)
    };
    loop {
        if cancel.load(Ordering::Acquire) || observer.lease.load(Ordering::Acquire) {
            break;
        }
        let now = millis(origin);
        if now >= spec.duration_ms {
            break;
        }
        if let Some(screen) = &observer.screen {
            if now >= next_frame && result.frames.len() < MAX_FRAMES {
                let before = millis(origin);
                match screen.frame(spec.output, origin) {
                    Ok(frame) => result.frames.push((frame.captured_ms as i64, frame)),
                    Err(_) => {
                        result.truncated = true;
                    }
                }
                result.frame_cost_ms += millis(origin).saturating_sub(before);
                next_frame = millis(origin) + spec.duration_ms.div_ceil(MAX_FRAMES as u64);
            }
        }
        let target = slot * spec.sample_ms;
        if target > spec.duration_ms {
            #[allow(clippy::disallowed_methods)]
            // sleep: exempt the capture lasts the requested duration, which only time ends; its
            // cancellation is a flag looked at every 20 ms
            let _ = seeddesk_wait::pause(&seeddesk_wait::Once::after(Duration::from_millis(
                spec.duration_ms.saturating_sub(millis(origin)).min(20),
            )));
            continue;
        }
        // Use one clock reading for the comparison and subtraction: a delayed
        // worker can cross the deadline between two reads.
        let now = millis(origin);
        if now < target {
            #[allow(clippy::disallowed_methods)]
            // sleep: exempt a sample is due at its slot on the capture's timeline, which only time
            // brings; the cancellation is a flag looked at every 20 ms
            let _ = seeddesk_wait::pause(&seeddesk_wait::Once::after(Duration::from_millis(
                (target - now).min(20),
            )));
            continue;
        }
        if now >= target + spec.sample_ms {
            result.dropped_slots += 1;
            slot += 1;
            continue;
        }
        let sample = observer.sample(origin, cancel);
        bytes += sample.value.to_string().len();
        if bytes > MAX_EVIDENCE_BYTES {
            result.truncated = true;
            break;
        }
        result.samples.push(sample);
        slot += 1;
    }
    result.end_ms = millis(origin);
    result
}

/// Conservatively map the guest's second-resolution wall timestamp into the host
/// monotonic retrieval bracket. Keep uncertainty, never align clocks by fiat.
fn interval_bounds(sample: &Sample, snapshot: &Snapshot) -> Option<(f64, f64)> {
    let wall = sample.value["guest_realtime_ms"].as_f64()?;
    let end_wall = snapshot.captured_unix_seconds as f64 * 1000.0;
    Some((
        sample.start_ms as f64 + end_wall - wall - snapshot.interval_seconds * 1000.0,
        sample.end_ms as f64 + end_wall + 1000.0 - wall,
    ))
}

fn aggregate(samples: &[Sample], duration_ms: u64) -> Value {
    let mut seen = BTreeSet::new();
    let mut counters = BTreeMap::<String, u64>::new();
    let mut phases = BTreeMap::<String, (u64, f64, f64)>::new();
    let mut records = Vec::new();
    let mut seconds = 0.0;
    let mut gaps = Vec::new();
    let mut previous: Option<(String, u64, f64)> = None;
    let mut source_run: Option<String> = None;
    let mut clock: Option<(f64, f64)> = None;
    let mut clock_valid = true;
    for sample in samples {
        if let (Some(wall), Some(mono)) = (
            sample.value["guest_realtime_ms"].as_f64(),
            sample.value["guest_monotonic_ms"].as_f64(),
        ) {
            if clock.is_some_and(|(w, m)| ((wall - w) - (mono - m)).abs() > 100.0 || mono < m) {
                clock_valid = false;
                gaps.push(json!({"reason":"guest_clock_discontinuity", "at_ms":sample.end_ms}));
            }
            clock = Some((wall, mono));
        }
        let Ok(snapshot) = serde_json::from_value::<Snapshot>(sample.value["performance"].clone())
        else {
            gaps.push(json!({"reason":"performance_unavailable", "start_ms":sample.start_ms,"end_ms":sample.end_ms}));
            continue;
        };
        if !seen.insert((snapshot.run_id.clone(), snapshot.sequence)) {
            continue;
        }
        let valid = snapshot.schema == seeddesk_core::performance::SNAPSHOT_SCHEMA
            && snapshot.interval_seconds.is_finite()
            && snapshot.interval_seconds > 0.0
            && snapshot.session_uptime_seconds.is_finite();
        if !valid {
            gaps.push(json!({"reason":"unsupported_or_invalid_record", "at_ms":sample.end_ms}));
        }
        let same_session =
            source_run.get_or_insert_with(|| snapshot.run_id.clone()) == &snapshot.run_id;
        let continuous = previous.as_ref().is_none_or(|(run, seq, uptime)| {
            run == &snapshot.run_id
                && Some(snapshot.sequence) == seq.checked_add(1)
                && snapshot.session_uptime_seconds > *uptime
        });
        if !continuous {
            gaps.push(json!({"reason":"missing_records_or_session_reset", "at_ms":sample.end_ms}));
        }
        previous = Some((
            snapshot.run_id.clone(),
            snapshot.sequence,
            snapshot.session_uptime_seconds,
        ));
        if snapshot.private {
            gaps.push(json!({"reason":"private_interval", "at_ms":sample.end_ms}));
        }
        let bounds = interval_bounds(sample, &snapshot);
        let included = valid
            && !snapshot.private
            && same_session
            && clock_valid
            && continuous
            && bounds.is_some_and(|(start, end)| start >= 0.0 && end <= duration_ms as f64);
        if included {
            seconds += snapshot.interval_seconds;
            for (name, count) in &snapshot.interval.counters {
                let value = counters.entry(name.clone()).or_default();
                *value = value.saturating_add(*count);
            }
            for (name, phase) in &snapshot.interval.phases {
                let sum = phases.entry(name.clone()).or_default();
                sum.0 = sum.0.saturating_add(phase.count);
                sum.1 += phase.total_ms;
                sum.2 = sum.2.max(phase.max_ms);
            }
        }
        records.push(json!({"run_id":snapshot.run_id,"sequence":snapshot.sequence,
            "schema":snapshot.schema,"broker_build_id":snapshot.broker_build_id,"generation_build_id":snapshot.generation_build_id,"generation_candidate_id":snapshot.generation_candidate_id,
            "retrieval_start_ms":sample.start_ms,"retrieval_end_ms":sample.end_ms,
            "guest_uptime_seconds":snapshot.session_uptime_seconds,"interval_seconds":snapshot.interval_seconds,
            "possible_interval_bounds_ms":bounds,"included_in_aggregate":included,
            "exclusion": if included {None} else if !valid {Some("unsupported_or_invalid_record")} else if snapshot.private {Some("private_interval")} else if !same_session {Some("different_session")} else if !clock_valid {Some("clock_discontinuity")} else if !continuous {Some("nonconsecutive_record")} else {Some("uncertain_or_outside_boundary")},
            "interval":snapshot.interval,"processes":snapshot.processes,"system":snapshot.system,
            "process_scope":"each named process group, for this record only"}));
    }
    let phases: BTreeMap<_,_> = phases.into_iter().map(|(name,(count,total,max))| (name,json!({"count":count,"total_ms":total,"mean_ms":if count>0 {total/count as f64}else{0.0},"max_ms":max}))).collect();
    let rates: BTreeMap<_, _> = ["surface_commits", "page_flips", "frames_queued"]
        .into_iter()
        .map(|name| {
            (
                name,
                (seconds > 0.0).then(|| counters.get(name).copied().unwrap_or(0) as f64 / seconds),
            )
        })
        .collect();
    json!({"session_run_id":source_run,"rates_per_second":rates,"scope":"all clients and outputs of the guest session; never app-specific FPS",
        "included_interval_seconds":seconds,"counters":counters,"phases":phases,
        "phase_accounting":"per-phase totals across included records; phases nest and must not be summed",
        "quantiles":"per-record only; merged quantiles unavailable without histogram buckets",
        "gaps":gaps,"records":records,"clock_valid":clock_valid,
        "coverage":"only complete, clock-bounded intervals inside the requested interval; boundary records and gaps are not extrapolated"})
}

impl Guest {
    pub(in super::super) fn arm_interaction(
        &mut self,
        spec: &CaptureSpec,
    ) -> Result<VmPortalReply> {
        spec.validate()?;
        ensure!(
            self.interaction_capture.is_none(),
            "finish or cancel the pending interaction capture first"
        );
        if spec.frames {
            super::super::display::validate_screen_output(self.profile, spec.output)?;
        }
        self.interaction_capture = Some(InteractionCapture::new(spec.clone()));
        Ok(VmPortalReply::new(
            VmPortalOutcome::Ok,
            "Interaction capture is armed. The next action starts its timeline.",
            json!({"capture":"armed","requested":spec,"diagnostic_only":true}),
        ))
    }

    pub(in super::super) fn trigger_interaction(&mut self) -> Result<()> {
        if self
            .interaction_capture
            .as_ref()
            .is_some_and(|c| c.origin.is_none())
        {
            let frames = self
                .interaction_capture
                .as_ref()
                .expect("present")
                .spec
                .frames;
            let observer = Observer::new(self, frames);
            self.interaction_capture
                .as_mut()
                .expect("present")
                .trigger(observer)?;
        }
        Ok(())
    }

    pub(in super::super) fn cancel_interaction(&mut self) {
        self.interaction_capture.take(); // Drop always cancels and joins.
    }

    pub(in super::super) fn finish_interaction(
        &mut self,
        stop: &VmRequestStop<'_>,
    ) -> Result<VmPortalReply> {
        let mut capture = self
            .interaction_capture
            .take()
            .context("arm an interaction capture before finishing it")?;
        ensure!(
            capture.origin.is_some(),
            "no action triggered the capture; arm again and perform the interaction"
        );
        while let Some(worker) = capture
            .worker
            .as_ref()
            .filter(|worker| !worker.is_finished())
        {
            stop.ensure_running("while finishing interaction capture")?;
            // The observer ending wakes this at once; the call's stop is a
            // flag, looked at every 20 ms.
            let _ = worker.wait(&seeddesk_wait::Once::after(Duration::from_millis(20)));
        }
        let collected = capture
            .worker
            .take()
            .context("capture was already consumed")?
            .join()
            .map_err(|_| anyhow::anyhow!("interaction observer stopped unexpectedly"))?;
        stop.ensure_running("after interaction capture")?;
        let performance = aggregate(&collected.samples, capture.spec.duration_ms);
        let canonical: Vec<_> = collected.samples.iter().map(|sample| json!({"start_ms":sample.start_ms,"end_ms":sample.end_ms,
            "observation":sample.value.get("canonical"),"error":sample.value.get("canonical_error").or_else(|| sample.value.get("collection_error"))})).collect();
        let mut images = Vec::new();
        let mut frames = Vec::new();
        for (index, (captured_ms, frame)) in collected.frames.into_iter().enumerate() {
            let png = seeddesk_core::png::encode_rgba(frame.width, frame.height, &frame.rgba)?;
            frames.push(
                json!({"captured_ms":captured_ms,"baseline":index == 0,"width":frame.width,"height":frame.height,"source_width":frame.source_width,"source_height":frame.source_height}),
            );
            images.push(base64(&png));
        }
        Ok(VmPortalReply::new(VmPortalOutcome::Ok, "Interaction capture finished. Coverage and collection costs are included; this is diagnostic evidence.", json!({
            "schema":1,"diagnostic_only":true,"revision_oid":self.revision_oid,"profile":self.profile.wire(),
            "authority":{"epoch":self.authority.epoch,"incarnation":self.authority.incarnation},
            "requested":capture.spec,"observed_end_ms":collected.end_ms,
            "observed":{"start_ms":0,"end_ms":collected.end_ms,"baseline_start_ms":collected.samples.first().map(|s|s.start_ms)},
            "clock_anchors":collected.samples.iter().map(|s|json!({"retrieval_start_ms":s.start_ms,"retrieval_end_ms":s.end_ms,"guest_realtime_ms":s.value.get("guest_realtime_ms"),"guest_monotonic_ms":s.value.get("guest_monotonic_ms")})).collect::<Vec<_>>(),
            "clock":"host monotonic milliseconds from trigger; guest wall-clock mapping retains round-trip and 1 second timestamp uncertainty",
            "performance":performance,"events":*capture.events.lock().unwrap_or_else(std::sync::PoisonError::into_inner),"canonical":canonical,"frames":frames,
            "limits":{"max_events":MAX_EVENTS,"dropped_events":capture.dropped_events.load(Ordering::Relaxed),"max_frames":MAX_FRAMES,
                "dropped_sample_slots":collected.dropped_slots,"evidence_limit_bytes":MAX_EVIDENCE_BYTES,"truncated":collected.truncated},
            "overhead":{"observer_round_trip_ms":collected.samples.iter().map(|s| s.end_ms-s.start_ms).sum::<i64>(),
                "frame_collection_ms":collected.frame_cost_ms,"scope":"observed collection wall time, overlapping actions; guest CPU and scheduling perturbation are not isolated or subtracted"}
        })).with_image_sequence(images))
    }
}

pub(in super::super) fn recorded_request(
    guest: &mut Guest,
    request: &VmToolRequest,
    stop: &VmRequestStop<'_>,
    call: Option<&str>,
) -> Result<VmPortalReply> {
    stop.ensure_running("before interaction")?;
    if request.triggers_screen_recording() {
        if matches!(
            request,
            VmToolRequest::RestartGuest | VmToolRequest::RestartSeedDesk { .. }
        ) {
            guest.cancel_interaction();
        }
        guest.interaction_count += 1;
        guest.trigger_screen_recording()?;
        guest.trigger_interaction()?;
    }
    stop.ensure_running("after capture baseline and before guest action")?;
    let start = guest
        .interaction_capture
        .as_ref()
        .and_then(InteractionCapture::offset);
    let previous_call = guest.interaction_call.take();
    guest.interaction_call = Some(call.map_or_else(
        || format!("action-{}", guest.interaction_count),
        str::to_owned,
    ));
    let result = execute_vm_request(guest, request, stop);
    let receipt_call = guest.interaction_call.take();
    guest.interaction_call = previous_call;
    if let Some(start) = start {
        if let Some(capture) = &mut guest.interaction_capture {
            match &result {
                Ok(reply) => capture.receipt(request.tool(), receipt_call.as_deref(), start, reply),
                Err(_) => capture.receipt(
                    request.tool(),
                    receipt_call.as_deref(),
                    start,
                    &VmPortalReply::new(VmPortalOutcome::Failed, "Interaction failed.", json!({})),
                ),
            }
        }
    }
    result
}

fn replay_step(
    guest: &mut Guest,
    step: &ExperimentStep,
    stop: &VmRequestStop<'_>,
    index: usize,
) -> Result<Value> {
    let call = format!("experiment-step-{index}");
    let mut result = replay_step_with(step, |request| {
        let reply = recorded_request(guest, request, stop, Some(&call))?;
        stop.ensure_running("after the experiment step")?;
        Ok(reply)
    })?;
    result["step_index"] = json!(index);
    result["call_id"] = json!(call);
    Ok(result)
}

fn replay_step_with(
    step: &ExperimentStep,
    mut invoke: impl FnMut(&VmToolRequest) -> Result<VmPortalReply>,
) -> Result<Value> {
    let reply = invoke(&step.request()?)?;
    ensure!(
        reply.outcome == VmPortalOutcome::Ok,
        "experiment step {} failed: {}",
        step.tool,
        reply.summary
    );
    ensure!(
        step.check(&reply.data),
        "experiment step {} did not satisfy its explicit checks",
        step.tool
    );
    if step.tool == "click_selector" {
        let matches = reply.data["matches"]
            .as_array()
            .context("selector returned no matches")?;
        ensure!(
            matches.len() == 1,
            "semantic click requires exactly one current match"
        );
        let handle = matches[0]["handle"]
            .as_str()
            .context("semantic match has no current handle")?;
        let clicked = invoke(&VmToolRequest::ClickUi {
            handle: handle.to_owned(),
        })?;
        ensure!(
            clicked.outcome == VmPortalOutcome::Ok,
            "semantic click failed: {}",
            clicked.summary
        );
    }
    Ok(
        json!({"tool":step.tool,"checks_passed":true,"outcome":reply.outcome.wire(),
        "checks":step.checks.iter().map(|check|json!({"pointer":check.pointer,"expected":check.equals,"observed":reply.data.pointer(&check.pointer)})).collect::<Vec<_>>()}),
    )
}

pub(in super::super) fn run_experiment(
    guest: &mut Guest,
    experiment: &Experiment,
    revision: &str,
    stop: &VmRequestStop<'_>,
) -> Result<VmPortalReply> {
    experiment.validate()?;
    crate::vm_experiment::exact_revision(revision)?;
    ensure!(
        guest.revision_oid == revision,
        "the guest is not running the explicitly selected revision"
    );
    ensure!(
        guest.profile == experiment.profile,
        "the guest profile differs from the saved experiment"
    );
    ensure!(
        guest.interaction_count == 0
            && guest.interaction_capture.is_none()
            && guest.screen_recording.is_none(),
        "replay requires a fresh guest; pause and boot the selected revision before replaying"
    );
    let machine_probe = "import json,os; from pathlib import Path; rows=Path('/proc/cpuinfo').open().read(65536).splitlines(); fields={}; [(fields.setdefault(k.strip(),v.strip())) for row in rows if ':' in row for k,v in [row.split(':',1)] if k.strip() in ('model name','flags')]; print(json.dumps({'cpus':os.cpu_count(),'kernel':os.uname().release,'architecture':os.uname().machine,'cpu':fields}))";
    let machine = guest.ssh_while_authorized(
        &format!("timeout 3s python3 -c {}", shell_quote(machine_probe)),
        Duration::from_secs(4),
        stop,
    )?;
    ensure!(
        machine.status.success() && machine.stdout.len() <= 8192,
        "the guest could not describe its machine profile"
    );
    guest.experiment_machine["guest"] = serde_json::from_slice::<Value>(&machine.stdout)
        .context("decode the guest machine profile")?;
    guest.interaction_count = 1; // A failed setup still consumes this fresh fixture state.
    let deadline = VM_EXPERIMENT_BUDGET.deadline(Duration::from_secs(120));
    let replay_stop = VmRequestStop {
        deadline: Some(stop.deadline.map_or(deadline, |outer| outer.min(deadline))),
        ..*stop
    };
    let mut steps = Vec::new();
    let outcome = (|| -> Result<()> {
        for step in &experiment.setup {
            ensure!(
                !VM_EXPERIMENT_BUDGET.expired(deadline),
                "experiment exceeded its two-minute execution budget"
            );
            steps.push(replay_step(guest, step, &replay_stop, steps.len())?);
        }
        guest.arm_interaction(&experiment.capture)?;
        for step in &experiment.actions {
            ensure!(
                !VM_EXPERIMENT_BUDGET.expired(deadline),
                "experiment exceeded its two-minute execution budget"
            );
            steps.push(replay_step(guest, step, &replay_stop, steps.len())?);
        }
        // Oracles see the completed interaction, including a drag's release.
        // Failure paths below still release again before returning evidence.
        guest.release_all_input()?;
        for step in &experiment.outcomes {
            replay_stop.ensure_running("before the experiment outcome check")?;
            steps.push(replay_step(guest, step, &replay_stop, steps.len())?);
        }
        Ok(())
    })();
    let release = guest.release_all_input();
    if stop.stopped() {
        guest.cancel_interaction();
        stop.ensure_running("during experiment")?;
    }
    let mut capture = if guest
        .interaction_capture
        .as_ref()
        .is_some_and(|c| c.origin.is_some())
    {
        guest.finish_interaction(stop)?
    } else {
        guest.cancel_interaction();
        VmPortalReply::new(
            VmPortalOutcome::Failed,
            "Experiment did not reach its interaction.",
            json!({}),
        )
    };
    let passed = outcome.is_ok() && release.is_ok();
    capture.outcome = if passed {
        VmPortalOutcome::Ok
    } else {
        VmPortalOutcome::Failed
    };
    capture.summary = if passed {
        "Experiment outcome checks passed. This replay is diagnostic only.".to_owned()
    } else {
        "Experiment failed; inspect the step results and failure detail.".to_owned()
    };
    capture.data["experiment"] = json!({"id":experiment.identity()?,"document":experiment,"revision_oid":revision,
        "machine":guest.experiment_machine,"fresh_overlay":true,"passed":passed,"failed_step":outcome.as_ref().err().map(|_|steps.len()),"steps":steps,
        "error":outcome.err().map(|e| super::super::process::bounded(&super::super::process::without_host_paths(&format!("{e:#}")),512)),
        "input_released":release.is_ok()});
    let performance = &capture.data["performance"];
    let intervals = performance["records"].as_array().map_or(0, |records| {
        records
            .iter()
            .filter(|r| r["included_in_aggregate"] == true)
            .count()
    });
    let usable = intervals > 0
        && performance["clock_valid"] == true
        && performance["gaps"].as_array().is_some_and(Vec::is_empty)
        && capture.data["limits"]["truncated"] == false
        && capture.data["limits"]["dropped_events"] == 0
        && capture.data["events"].as_array().is_some_and(|events| {
            events.iter().any(|event| {
                event["tool"] == "input-send-event"
                    && event["outcome"] == "ok"
                    && event["within_requested_interval"] == true
            }) && events
                .iter()
                .filter(|event| event["tool"] == "input-send-event")
                .all(|event| event["within_requested_interval"] == true)
        });
    let comparison = crate::vm_experiment::ComparisonEvidence {
        schema: 1,
        diagnostic_only: true,
        experiment_id: experiment.identity()?,
        revision_oid: revision.to_owned(),
        machine: guest.experiment_machine.clone(),
        fresh_overlay: true,
        checks_passed: passed,
        coverage: json!({"usable":usable,"included_intervals":intervals,"requested":experiment.capture}),
        aggregate: json!({"interval_seconds":performance["included_interval_seconds"],"counters":performance["counters"],"phases":performance["phases"],"rates_per_second":performance["rates_per_second"]}),
    };
    capture.data["comparison"] = serde_json::to_value(comparison)?;
    Ok(capture)
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_core::performance::{MeasurementReport, PhaseReport};

    fn sample(sequence: u64, second: i64, count: u64, total: f64) -> Sample {
        let snapshot = Snapshot {
            window_control: Default::default(),
            schema: seeddesk_core::performance::SNAPSHOT_SCHEMA,
            sequence,
            run_id: "run".into(),
            broker_build_id: "broker".into(),
            generation_build_id: "desktop".into(),
            generation_candidate_id: "candidate".into(),
            captured_unix_seconds: second,
            session_uptime_seconds: second as f64,
            interval_seconds: 1.0,
            private: false,
            desktop: Default::default(),
            graphics: Default::default(),
            appearance: None,
            system: Default::default(),
            processes: Default::default(),
            background_io: Default::default(),
            session: MeasurementReport {
                counters: BTreeMap::from([("surface_commits".into(), 999_999)]),
                ..Default::default()
            },
            interval: MeasurementReport {
                counters: BTreeMap::from([("surface_commits".into(), count)]),
                phases: BTreeMap::from([(
                    "page_flip".into(),
                    PhaseReport {
                        count,
                        total_ms: total,
                        max_ms: total,
                        p99_ms: 999.,
                        ..Default::default()
                    },
                )]),
                ..Default::default()
            },
        };
        Sample {
            start_ms: second * 1000 + 500,
            end_ms: second * 1000 + 510,
            value: json!({"guest_realtime_ms":second*1000+500,"guest_monotonic_ms":second*1000+500,"performance":snapshot}),
        }
    }

    #[test]
    fn replay_rebinds_semantic_clicks_and_rejects_wrong_or_missing_outcomes() {
        let step = ExperimentStep {
            tool: "click_selector".into(),
            arguments: json!({"application_id":"notepad","role":"button","label":"Save","condition":"present","timeout_ms":1000}),
            checks: vec![],
        };
        for current_handle in ["first-incarnation-handle", "second-incarnation-handle"] {
            let mut calls = Vec::new();
            replay_step_with(&step, |request| {
                calls.push(request.tool());
                if let VmToolRequest::ClickUi { handle } = request {
                    assert_eq!(handle, current_handle);
                }
                Ok(VmPortalReply::new(
                    VmPortalOutcome::Ok,
                    "observed",
                    json!({"matches":[{"handle":current_handle}]}),
                ))
            })
            .unwrap();
            assert_eq!(calls, ["wait_for_ui", "click_ui"]);
        }
        assert!(replay_step_with(&step, |_| Ok(VmPortalReply::new(
            VmPortalOutcome::Ok,
            "ambiguous",
            json!({"matches":[{"handle":"one"},{"handle":"two"}]})
        )))
        .is_err());
        let outcome = ExperimentStep {
            tool: "fixture_download".into(),
            arguments: json!({"path":"saved.txt","max_bytes":32}),
            checks: vec![crate::vm_experiment::OutcomeCheck {
                pointer: "/text".into(),
                equals: json!("saved content"),
            }],
        };
        for data in [json!({"text":"old content"}), json!({})] {
            assert!(replay_step_with(&outcome, |_| Ok(VmPortalReply::new(
                VmPortalOutcome::Ok,
                "read",
                data.clone()
            )))
            .is_err());
        }
        assert!(replay_step_with(&outcome, |_| Ok(VmPortalReply::new(
            VmPortalOutcome::Ok,
            "read",
            json!({"text":"saved content"})
        )))
        .is_ok());
    }

    #[test]
    fn interval_aggregation_deduplicates_and_weights_means_without_inventing_quantiles() {
        let samples = vec![
            sample(1, 2, 2, 4.),
            sample(1, 2, 2, 4.),
            sample(2, 3, 4, 16.),
        ];
        let result = aggregate(&samples, 6000);
        assert_eq!(result["counters"]["surface_commits"], 6);
        assert_eq!(result["included_interval_seconds"], 2.0);
        assert_eq!(result["phases"]["page_flip"]["mean_ms"], 20.0 / 6.0);
        assert!(result["phases"]["page_flip"].get("p99_ms").is_none());
        assert_eq!(result["records"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn uncertain_boundaries_gaps_resets_and_clock_jumps_are_explicit() {
        let samples = vec![
            sample(1, 0, 100, 100.),
            sample(2, 2, 1, 1.),
            sample(4, 4, 100, 100.),
        ];
        let result = aggregate(&samples, 4500);
        assert_eq!(result["counters"]["surface_commits"], 1);
        assert_eq!(result["gaps"].as_array().unwrap().len(), 1);
        let mut jump = sample(3, 3, 10, 10.);
        jump.value["guest_monotonic_ms"] = json!(1000);
        let result = aggregate(&[sample(2, 2, 1, 1.), jump], 6000);
        assert_eq!(result["clock_valid"], false);
        assert_eq!(result["records"][1]["included_in_aggregate"], false);
        let mut reset = sample(1, 3, 10, 10.);
        reset.value["performance"]["run_id"] = json!("another");
        let mut later = sample(2, 4, 20, 20.);
        later.value["performance"]["run_id"] = json!("another");
        let reset_result = aggregate(&[sample(2, 2, 1, 1.), reset, later], 6000);
        assert_eq!(reset_result["counters"]["surface_commits"], 1);
        assert_eq!(
            reset_result["gaps"][0]["reason"],
            "missing_records_or_session_reset"
        );
    }

    #[test]
    fn private_intervals_record_a_gap_keep_continuity_and_leave_sums_unchanged() {
        let first = sample(1, 2, 2, 4.);
        let mut private = sample(2, 3, 99, 50.);
        private.value["performance"]["private"] = json!(true);
        let third = sample(3, 4, 4, 16.);
        let result = aggregate(&[first, private, third], 6000);
        assert_eq!(result["counters"]["surface_commits"], 6);
        assert_eq!(result["included_interval_seconds"], 2.0);
        assert_eq!(result["phases"]["page_flip"]["count"], 6);
        assert_eq!(result["gaps"].as_array().unwrap().len(), 1);
        assert_eq!(result["gaps"][0]["reason"], "private_interval");
        assert_eq!(result["records"][1]["included_in_aggregate"], false);
        assert_eq!(result["records"][1]["exclusion"], "private_interval");
        assert_eq!(result["records"][2]["included_in_aggregate"], true);
    }

    fn spec() -> CaptureSpec {
        CaptureSpec {
            duration_ms: 30000,
            sample_ms: 500,
            frames: false,
            output: 0,
        }
    }

    #[test]
    fn drop_cancels_and_joins_the_capture_worker() {
        let mut capture = InteractionCapture::new(spec());
        let cancel = Arc::clone(&capture.cancel);
        let (sender, receiver) = crate::events::mpsc::channel();
        capture.worker = Some(
            seeddesk_wait::spawn(std::thread::Builder::new(), move || {
                while !cancel.load(Ordering::Acquire) {
                    std::thread::yield_now();
                }
                sender.send(()).unwrap();
                Collected {
                    samples: vec![],
                    frames: vec![],
                    frame_cost_ms: 0,
                    dropped_slots: 0,
                    truncated: false,
                    end_ms: 0,
                }
            })
            .unwrap(),
        );
        drop(capture);
        assert!(receiver.try_recv().is_ok(), "Drop must join, not detach");
    }

    #[test]
    fn revoked_capture_exits_before_collecting_another_sample() {
        let observer = Observer {
            ssh_args: vec![],
            screen: None,
            lease: Arc::new(AtomicBool::new(true)),
        };
        let result = collect(
            observer,
            spec(),
            seeddesk_core::clock::behaviour(),
            sample(1, 1, 1, 1.),
            None,
            0,
            &AtomicBool::new(false),
        );
        assert_eq!(result.samples.len(), 1);
        assert!(result.frames.is_empty());
    }

    #[test]
    fn input_transport_runs_inside_capture_without_a_second_input_executor() {
        use crate::vm_controller::guest::test_support::{
            keyboard_guest, qmp_recorder, qmp_test_directory,
        };
        let temporary = qmp_test_directory();
        let socket = temporary.path().join("qmp.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let (server, requests) = qmp_recorder(listener, 1);
        let mut guest = keyboard_guest(
            temporary.path(),
            socket,
            crate::vm_lease::VmAuthority {
                epoch: 1,
                incarnation: 2,
            },
        );
        let mut capture = InteractionCapture::new(spec());
        // Exercise the real trigger and live observer thread. SSH's local version
        // query supplies a bounded unavailable sample without opening a network
        // connection; aggregation is covered separately with exact clock fixtures.
        capture
            .trigger(Observer {
                ssh_args: vec!["-V".into()],
                screen: None,
                lease: Arc::new(AtomicBool::new(false)),
            })
            .unwrap();
        assert!(!capture.worker.as_ref().unwrap().is_finished());
        guest.interaction_capture = Some(capture);
        guest.interaction_call = Some("test-input".into());
        guest
            .send_input(
                json!([{"type":"key","data":{"down":false,"key":{"type":"qcode","data":"esc"}}}]),
            )
            .unwrap();
        server.join().unwrap();
        assert_eq!(requests.recv().unwrap()["execute"], "input-send-event");
        let events = guest
            .interaction_capture
            .as_ref()
            .unwrap()
            .events
            .lock()
            .unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["within_requested_interval"], true);
        assert_eq!(events[0]["call_id"], "test-input");
        drop(events);
        guest.cancel_interaction();
        guest.process.kill().unwrap();
        guest.process.wait().unwrap();
    }
    #[test]
    fn an_expired_replay_deadline_cannot_send_an_input_or_start_capture() {
        use crate::vm_controller::guest::test_support::{keyboard_guest, qmp_test_directory};
        let temporary = qmp_test_directory();
        let mut guest = keyboard_guest(
            temporary.path(),
            temporary.path().join("absent.sock"),
            crate::vm_lease::VmAuthority {
                epoch: 1,
                incarnation: 1,
            },
        );
        guest.interaction_capture = Some(InteractionCapture::new(spec()));
        let lease = AtomicBool::new(false);
        let stop = VmRequestStop {
            lease: &lease,
            call: None,
            deadline: Some(VM_EXPERIMENT_BUDGET.now()),
        };
        let result = recorded_request(
            &mut guest,
            &VmToolRequest::PressKey {
                key: "escape".into(),
                times: 1,
            },
            &stop,
            None,
        );
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("execution deadline"));
        assert_eq!(guest.interaction_count, 0);
        assert!(guest.interaction_capture.as_ref().unwrap().origin.is_none());
        guest.cancel_interaction();
        guest.process.kill().unwrap();
        guest.process.wait().unwrap();
    }
}
