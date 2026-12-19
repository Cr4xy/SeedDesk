//! Bounded frame, audio, and screen-recording operations.

use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Context, Result};
use serde_json::json;

use super::super::display::validate_screen_output;
use super::super::display::ScreenCapture;
use super::super::guest::Guest;
use super::super::process::now_unix_ms;
use super::super::process::shell_quote;
use super::super::request::wait_while_authorized;
use super::super::request::VmRequestStop;
use crate::vm_bridge::{
    base64, screen_recording_frame_count, VmPortalOutcome, VmPortalReply, AUDIO_CAPTURE_BITS,
    AUDIO_CAPTURE_CHANNELS, AUDIO_CAPTURE_RATE, MAX_FRAME_CAPTURE_FRAMES,
    MAX_FRAME_CAPTURE_PNG_BYTES, MAX_SCREEN_RECORDING_DURATION_MS, MAX_SCREEN_RECORDING_FPS,
    MAX_SCREEN_RECORDING_FRAMES, MIN_SCREEN_RECORDING_DURATION_MS, MIN_SCREEN_RECORDING_FPS,
};

/// Recording frames are individually visible to the model. Keeping each one
/// inside this box makes the worst-case uncompressed sequence fit comfortably
/// inside the portal's bounded answer while leaving UI detail readable.
pub(in super::super) const MAX_SCREEN_RECORDING_WIDTH: u32 = 640;
pub(in super::super) const MAX_SCREEN_RECORDING_HEIGHT: u32 = 400;
pub(in super::super) const SCREEN_RECORDING_CANCEL_POLL: Duration = Duration::from_millis(20);

#[derive(Clone, Copy, Debug)]
pub(in super::super) struct ScreenRecordingSpec {
    pub(in super::super) duration_ms: u64,
    pub(in super::super) frames_per_second: u32,
    pub(in super::super) output: u32,
}

pub(in super::super) struct ScreenRecording {
    pub(in super::super) spec: ScreenRecordingSpec,
    pub(in super::super) state: ScreenRecordingState,
}

pub(in super::super) enum ScreenRecordingState {
    /// Model/tool round trips can be longer than the clip itself. Arming first
    /// and beginning immediately before the next guest operation keeps that
    /// latency out of the interval the model meant to observe.
    Armed,
    Running {
        cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
        worker: Option<std::thread::JoinHandle<Result<CompletedScreenRecording>>>,
    },
}

pub(in super::super) struct CompletedScreenRecording {
    pub(in super::super) frames: Vec<ScreenRecordingFrame>,
    pub(in super::super) elapsed_ms: u64,
}

pub(in super::super) struct ScreenRecordingFrame {
    pub(in super::super) captured_ms: u64,
    pub(in super::super) source_width: u32,
    pub(in super::super) source_height: u32,
    pub(in super::super) width: u32,
    pub(in super::super) height: u32,
    pub(in super::super) rgba: Vec<u8>,
}
pub(in super::super) fn fit_recording_frame(
    source_width: u32,
    source_height: u32,
    rgba: Vec<u8>,
    max_width: u32,
    max_height: u32,
) -> (u32, u32, Vec<u8>) {
    if source_width <= max_width && source_height <= max_height {
        return (source_width, source_height, rgba);
    }
    let width_limited = u64::from(source_width) * u64::from(max_height)
        >= u64::from(source_height) * u64::from(max_width);
    let (width, height) = if width_limited {
        (
            max_width,
            u32::try_from(
                (u64::from(source_height) * u64::from(max_width)) / u64::from(source_width),
            )
            .unwrap_or(1)
            .max(1),
        )
    } else {
        (
            u32::try_from(
                (u64::from(source_width) * u64::from(max_height)) / u64::from(source_height),
            )
            .unwrap_or(1)
            .max(1),
            max_height,
        )
    };
    let mut fitted = Vec::with_capacity(width as usize * height as usize * 4);
    for row in 0..height {
        let source_row = u64::from(row) * u64::from(source_height) / u64::from(height);
        for column in 0..width {
            let source_column = u64::from(column) * u64::from(source_width) / u64::from(width);
            let source =
                usize::try_from((source_row * u64::from(source_width) + source_column) * 4)
                    .unwrap_or(0);
            fitted.extend_from_slice(&rgba[source..source + 4]);
        }
    }
    (width, height, fitted)
}

impl ScreenRecording {
    pub(in super::super) fn new(spec: ScreenRecordingSpec) -> Self {
        Self {
            spec,
            state: ScreenRecordingState::Armed,
        }
    }

    pub(in super::super) fn trigger(&mut self, capture: ScreenCapture) -> Result<()> {
        if !matches!(self.state, ScreenRecordingState::Armed) {
            return Ok(());
        }
        let mut first = capture.frame(self.spec.output, seeddesk_core::clock::behaviour())?;
        // Start the interval after the synchronous baseline completes so QEMU baseline capture time
        // neither consumes the first sample slot nor lets catch-up capture race the interaction.
        first.captured_ms = 0;
        let started = seeddesk_core::clock::behaviour();
        let spec = self.spec;
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let worker_cancel = std::sync::Arc::clone(&cancel);
        let worker = std::thread::Builder::new()
            .name("mutator-vm-screen-recording".to_owned())
            .spawn(move || capture_screen_recording(capture, spec, first, started, &worker_cancel))
            .context("start the guest screen recording worker")?;
        self.state = ScreenRecordingState::Running {
            cancel,
            worker: Some(worker),
        };
        Ok(())
    }

    pub(in super::super) fn finish(mut self) -> Result<CompletedScreenRecording> {
        let ScreenRecordingState::Running { worker, .. } = &mut self.state else {
            bail!("the guest screen recording was never triggered");
        };
        let worker = worker
            .take()
            .context("the guest screen recording was already consumed")?;
        worker.join().map_err(|_| {
            anyhow::anyhow!("the guest screen recording worker stopped unexpectedly")
        })?
    }

    pub(in super::super) fn cancel(&mut self) {
        if let ScreenRecordingState::Running { cancel, worker } = &mut self.state {
            cancel.store(true, std::sync::atomic::Ordering::Release);
            if let Some(worker) = worker.take() {
                let _ = worker.join();
            }
        }
    }
}

pub(in super::super) fn capture_screen_recording(
    capture: ScreenCapture,
    spec: ScreenRecordingSpec,
    first: ScreenRecordingFrame,
    started: Instant,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<CompletedScreenRecording> {
    let expected = screen_recording_frame_count(spec.duration_ms, spec.frames_per_second);
    ensure!(
        expected <= u64::from(MAX_SCREEN_RECORDING_FRAMES),
        "the screen recording exceeded its frame bound"
    );
    let expected = usize::try_from(expected).context("screen recording frame count")?;
    let mut frames = Vec::with_capacity(expected);
    frames.push(first);
    for index in 1..expected {
        let target_ms = (u64::try_from(index).unwrap_or(u64::MAX) * 1_000
            / u64::from(spec.frames_per_second))
        .min(spec.duration_ms);
        let target = started + Duration::from_millis(target_ms);
        while seeddesk_core::clock::behaviour() < target {
            if cancel.load(std::sync::atomic::Ordering::Acquire) {
                bail!("the guest screen recording was canceled");
            }
            let remaining = target.saturating_duration_since(seeddesk_core::clock::behaviour());
            if !remaining.is_zero() {
                #[allow(clippy::disallowed_methods)]
                // sleep: exempt a recording's next frame is due at its frame time, which only time
                // brings; its cancellation is a flag looked at meanwhile
                let _ = seeddesk_wait::pause(&seeddesk_wait::Once::after(
                    target
                        .saturating_duration_since(seeddesk_core::clock::behaviour())
                        .min(SCREEN_RECORDING_CANCEL_POLL),
                ));
            }
        }
        if cancel.load(std::sync::atomic::Ordering::Acquire) {
            bail!("the guest screen recording was canceled");
        }
        frames.push(capture.frame(spec.output, started)?);
    }
    Ok(CompletedScreenRecording {
        frames,
        elapsed_ms: u64::try_from(seeddesk_core::clock::behaviour_since(started).as_millis())
            .unwrap_or(u64::MAX),
    })
}

impl Guest {
    pub(in super::super) fn arm_screen_recording(
        &mut self,
        duration_ms: u64,
        frames_per_second: u32,
        output: u32,
    ) -> Result<VmPortalReply> {
        validate_screen_output(self.profile, output)?;
        ensure!(
            (MIN_SCREEN_RECORDING_DURATION_MS..=MAX_SCREEN_RECORDING_DURATION_MS)
                .contains(&duration_ms),
            "screen recording duration_ms must be between {MIN_SCREEN_RECORDING_DURATION_MS} and {MAX_SCREEN_RECORDING_DURATION_MS}"
        );
        ensure!(
            (MIN_SCREEN_RECORDING_FPS..=MAX_SCREEN_RECORDING_FPS)
                .contains(&frames_per_second),
            "screen recording frames_per_second must be between {MIN_SCREEN_RECORDING_FPS} and {MAX_SCREEN_RECORDING_FPS}"
        );
        if self.screen_recording.is_some() {
            return Ok(VmPortalReply::new(
                VmPortalOutcome::Refused,
                "This guest already has a screen recording to finish. Call finish_screen_recording before arming another one.",
                json!({"recording": "pending"}),
            ));
        }
        let frames = screen_recording_frame_count(duration_ms, frames_per_second);
        ensure!(
            frames <= u64::from(MAX_SCREEN_RECORDING_FRAMES),
            "the screen recording exceeded its frame bound"
        );
        self.screen_recording = Some(ScreenRecording::new(ScreenRecordingSpec {
            duration_ms,
            frames_per_second,
            output,
        }));
        Ok(VmPortalReply::new(
            VmPortalOutcome::Ok,
            format!(
                "Armed a {duration_ms} ms recording of guest output {output} at \
                 {frames_per_second} frame(s) per second. The next guest operation will trigger it."
            ),
            json!({
                "recording": "armed",
                "output": output,
                "duration_ms": duration_ms,
                "frames_per_second": frames_per_second,
                "frames": frames,
                "trigger": "next_guest_operation",
            }),
        ))
    }

    pub(in super::super) fn trigger_screen_recording(&mut self) -> Result<()> {
        let capture = self.screen_capture();
        if let Some(recording) = self.screen_recording.as_mut() {
            recording.trigger(capture)?;
        }
        Ok(())
    }

    pub(in super::super) fn finish_screen_recording(&mut self) -> Result<VmPortalReply> {
        if self.screen_recording.is_none() {
            return Ok(VmPortalReply::new(
                VmPortalOutcome::Refused,
                "This guest has no screen recording to finish. Call start_screen_recording first.",
                json!({"recording": "none"}),
            ));
        }
        // Finishing immediately after arming is the passive-recording form.
        self.trigger_screen_recording()?;
        let recording = self
            .screen_recording
            .take()
            .expect("the screen recording was present before it was triggered");
        let spec = recording.spec;
        let completed = recording.finish()?;
        let elapsed_ms = completed.elapsed_ms;
        let mut images = Vec::with_capacity(completed.frames.len());
        let mut frames = Vec::with_capacity(completed.frames.len());
        let mut total_png_bytes = 0_usize;
        for (index, frame) in completed.frames.into_iter().enumerate() {
            let png = seeddesk_core::png::encode_rgba(frame.width, frame.height, &frame.rgba)
                .context("encode one guest screen recording frame as a PNG")?;
            total_png_bytes = total_png_bytes.saturating_add(png.len());
            frames.push(json!({
                "index": index,
                "captured_ms": frame.captured_ms,
                "source_viewport": {"width": frame.source_width, "height": frame.source_height},
                "image_viewport": {"width": frame.width, "height": frame.height},
                "bytes": png.len(),
            }));
            images.push(base64(&png));
        }
        let frame_count = images.len();
        Ok(VmPortalReply::new(
            VmPortalOutcome::Ok,
            format!(
                "Recorded {frame_count} ordered frame(s) from guest output {}. The following \
                 images run from earliest to latest.",
                spec.output
            ),
            json!({
                "recording": "finished",
                "output": spec.output,
                "requested_duration_ms": spec.duration_ms,
                "actual_duration_ms": elapsed_ms,
                "frames_per_second": spec.frames_per_second,
                "total_png_bytes": total_png_bytes,
                "frames": frames,
            }),
        )
        .with_image_sequence(images))
    }

    pub(in super::super) fn cancel_screen_recording(&mut self) {
        if let Some(mut recording) = self.screen_recording.take() {
            recording.cancel();
        }
    }
}
pub(in super::super) fn capture_frames(
    guest: &Guest,
    duration_ms: u64,
    fps: u32,
    output: u32,
    stop: &VmRequestStop<'_>,
) -> Result<VmPortalReply> {
    if output >= guest.output_count() {
        return Ok(VmPortalReply::new(
            VmPortalOutcome::Refused,
            format!(
                "The {} profile has {} visible output(s), so output {output} cannot be recorded.",
                guest.profile.wire(),
                guest.output_count()
            ),
            json!({
                "source": "recorded_display_frames",
                "output": output,
                "available_outputs": guest.output_count(),
                "profile": guest.profile.wire(),
            }),
        ));
    }
    let schedule = frame_capture_schedule(duration_ms, fps);
    let scheduled = schedule.len();
    debug_assert!(scheduled <= MAX_FRAME_CAPTURE_FRAMES);
    let interval = Duration::from_secs_f64(1.0 / f64::from(fps));
    let started = seeddesk_core::clock::behaviour();
    let started_unix_ms = now_unix_ms();
    let mut frames = Vec::with_capacity(scheduled);
    let mut images = Vec::with_capacity(scheduled);
    let mut dropped = Vec::new();
    let mut payload_bytes = 0_usize;
    let mut payload_truncated = false;

    for (sequence, target) in schedule.iter().copied().enumerate() {
        let elapsed = seeddesk_core::clock::behaviour_since(started);
        if elapsed < target {
            wait_while_authorized(stop, target - elapsed)?;
        } else if sequence > 0 && elapsed >= target + interval {
            dropped.push(json!({
                "sequence": sequence,
                "scheduled_offset_ms": u64::try_from(target.as_millis()).unwrap_or(u64::MAX),
                "reason": "capture_late",
                "observed_lateness_ms": u64::try_from((elapsed - target).as_millis()).unwrap_or(u64::MAX),
            }));
            continue;
        }

        wait_while_authorized(stop, Duration::ZERO)?;
        let capture_started = seeddesk_core::clock::behaviour_since(started);
        let observed_unix_ms = now_unix_ms();
        let (width, height, png) = guest.screen(output)?;
        let captured = seeddesk_core::clock::behaviour_since(started);
        if payload_bytes.saturating_add(png.len()) > MAX_FRAME_CAPTURE_PNG_BYTES {
            dropped.push(json!({
                "sequence": sequence,
                "scheduled_offset_ms": u64::try_from(target.as_millis()).unwrap_or(u64::MAX),
                "reason": "payload_limit",
                "png_bytes": png.len(),
            }));
            for (later_sequence, later_target) in
                schedule.iter().copied().enumerate().skip(sequence + 1)
            {
                dropped.push(json!({
                    "sequence": later_sequence,
                    "scheduled_offset_ms": u64::try_from(later_target.as_millis()).unwrap_or(u64::MAX),
                    "reason": "capture_stopped_after_payload_limit",
                }));
            }
            payload_truncated = true;
            break;
        }
        payload_bytes += png.len();
        frames.push(json!({
            "sequence": sequence,
            "scheduled_offset_ms": u64::try_from(target.as_millis()).unwrap_or(u64::MAX),
            "capture_started_offset_ms": u64::try_from(capture_started.as_millis()).unwrap_or(u64::MAX),
            "captured_offset_ms": u64::try_from(captured.as_millis()).unwrap_or(u64::MAX),
            "observed_unix_ms": observed_unix_ms,
            "lateness_ms": u64::try_from(capture_started.saturating_sub(target).as_millis()).unwrap_or(u64::MAX),
            "capture_duration_ms": u64::try_from((captured - capture_started).as_millis()).unwrap_or(u64::MAX),
            "width": width,
            "height": height,
            "png_bytes": png.len(),
        }));
        images.push(base64(&png));
    }
    debug_assert_eq!(images.len() + dropped.len(), scheduled);
    let elapsed_ms = u64::try_from(seeddesk_core::clock::behaviour_since(started).as_millis())
        .unwrap_or(u64::MAX);
    Ok(VmPortalReply::new(
        VmPortalOutcome::Ok,
        format!(
            "Captured {} timestamped frame(s) from guest output {output}; {} scheduled frame(s) were dropped.",
            images.len(),
            dropped.len()
        ),
        json!({
            "source": "recorded_display_frames",
            "output": output,
            "requested": {"duration_ms": duration_ms, "fps": fps, "frames": scheduled},
            "capture_started_unix_ms": started_unix_ms,
            "elapsed_ms": elapsed_ms,
            "frames": frames,
            "captured_frames": images.len(),
            "dropped_frames": dropped.len(),
            "dropped": dropped,
            "payload": {
                "format": "png_sequence",
                "png_bytes": payload_bytes,
                "limit_bytes": MAX_FRAME_CAPTURE_PNG_BYTES,
                "truncated": payload_truncated,
            },
            "accounting": "recorded screen observations; not compositor commits, rendered frames, or display presentations",
        }),
    )
    .with_images(images))
}

pub(in super::super) fn frame_capture_schedule(duration_ms: u64, fps: u32) -> Vec<Duration> {
    let count = usize::try_from(
        duration_ms
            .saturating_mul(u64::from(fps))
            .saturating_add(999)
            / 1_000,
    )
    .unwrap_or(MAX_FRAME_CAPTURE_FRAMES)
    .min(MAX_FRAME_CAPTURE_FRAMES);
    (0..count)
        .map(|sequence| {
            Duration::from_secs_f64(
                f64::from(u32::try_from(sequence).unwrap_or(u32::MAX)) / f64::from(fps),
            )
        })
        .collect()
}

pub(in super::super) fn pcm_wav(samples: &[u8]) -> Result<Vec<u8>> {
    ensure!(
        samples.len() <= u32::MAX as usize,
        "guest audio exceeded the WAV size range"
    );
    let data_bytes = u32::try_from(samples.len())?;
    let bytes_per_sample = u32::from(AUDIO_CAPTURE_BITS / 8);
    let byte_rate = AUDIO_CAPTURE_RATE
        .saturating_mul(u32::from(AUDIO_CAPTURE_CHANNELS))
        .saturating_mul(bytes_per_sample);
    let block_align = AUDIO_CAPTURE_CHANNELS.saturating_mul(AUDIO_CAPTURE_BITS / 8);
    let mut wav = Vec::with_capacity(samples.len() + 44);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&data_bytes.saturating_add(36).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16_u32.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&AUDIO_CAPTURE_CHANNELS.to_le_bytes());
    wav.extend_from_slice(&AUDIO_CAPTURE_RATE.to_le_bytes());
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&block_align.to_le_bytes());
    wav.extend_from_slice(&AUDIO_CAPTURE_BITS.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());
    wav.extend_from_slice(samples);
    Ok(wav)
}

pub(in super::super) fn pcm_signal(samples: &[u8]) -> (u64, f64, f64) {
    let mut nonzero = 0_u64;
    let mut peak = 0_u32;
    let mut square_sum = 0_f64;
    let mut count = 0_u64;
    for pair in samples.as_chunks::<2>().0 {
        let sample = i16::from_le_bytes(*pair);
        let magnitude = u32::from(sample.unsigned_abs());
        nonzero += u64::from(magnitude != 0);
        peak = peak.max(magnitude);
        let normalized = f64::from(sample) / 32768.0;
        square_sum += normalized * normalized;
        count += 1;
    }
    let rms = if count == 0 {
        0.0
    } else {
        (square_sum / count as f64).sqrt()
    };
    (nonzero, f64::from(peak) / 32768.0, rms)
}

pub(in super::super) fn capture_audio(
    guest: &Guest,
    duration_ms: u64,
    stop: &VmRequestStop<'_>,
) -> Result<VmPortalReply> {
    let bytes_per_second = u64::from(AUDIO_CAPTURE_RATE)
        .saturating_mul(u64::from(AUDIO_CAPTURE_CHANNELS))
        .saturating_mul(u64::from(AUDIO_CAPTURE_BITS / 8));
    let expected_bytes = duration_ms.saturating_mul(bytes_per_second) / 1_000;
    let script = format!(
        "set -eu; uid=$(id -u); export XDG_RUNTIME_DIR=/run/user/$uid; \
         export PULSE_SERVER=unix:$XDG_RUNTIME_DIR/pulse/native; \
         sink=$(pactl get-default-sink); test -n \"$sink\"; \
         pactl list short sources | awk -v wanted=\"$sink.monitor\" '$2 == wanted {{ found=1 }} END {{ exit !found }}'; \
         parec --raw --device=\"$sink.monitor\" --format=s16le --rate={} --channels={} | head -c {}",
        AUDIO_CAPTURE_RATE, AUDIO_CAPTURE_CHANNELS, expected_bytes
    );
    let command = format!("sh -lc {}", shell_quote(&script));
    let started = seeddesk_core::clock::measurement();
    let started_unix_ms = now_unix_ms();
    let output = guest.ssh_while_authorized(
        &command,
        Duration::from_millis(duration_ms.saturating_add(10_000)),
        stop,
    )?;
    if !output.status.success() {
        return Ok(VmPortalReply::new(
            VmPortalOutcome::Refused,
            "The guest has no reachable output-sink monitor, so no audio source was opened.",
            json!({
                "source": "guest_output_sink_monitor",
                "requested_duration_ms": duration_ms,
                "status": output.status.code(),
                "host_audio_reachable": false,
                "microphone_reachable": false,
            }),
        ));
    }
    let limit = usize::try_from(expected_bytes)?;
    let payload_truncated = output.stdout.len() > limit;
    let received = output.stdout.len().min(limit);
    let block_align = usize::from(AUDIO_CAPTURE_CHANNELS * (AUDIO_CAPTURE_BITS / 8));
    let complete = received - received % block_align;
    let discarded_partial_frame_bytes = received - complete;
    let samples = &output.stdout[..complete];
    let duration_truncated = samples.len() < limit;
    let captured_duration_ms = u64::try_from(samples.len())
        .unwrap_or(u64::MAX)
        .saturating_mul(1_000)
        / bytes_per_second;
    let wav = pcm_wav(samples)?;
    let (nonzero_samples, peak, rms) = pcm_signal(samples);
    let elapsed_ms = u64::try_from(seeddesk_core::clock::measured_since(started).as_millis())
        .unwrap_or(u64::MAX);
    Ok(VmPortalReply::new(
        VmPortalOutcome::Ok,
        format!(
            "Captured {} ms of guest output audio; the recording contains {}.",
            captured_duration_ms,
            if nonzero_samples == 0 {
                "digital silence"
            } else {
                "a signal"
            }
        ),
        json!({
            "source": "guest_output_sink_monitor",
            "requested_duration_ms": duration_ms,
            "captured_duration_ms": captured_duration_ms,
            "capture_started_unix_ms": started_unix_ms,
            "capture_finished_unix_ms": now_unix_ms(),
            "elapsed_ms": elapsed_ms,
            "format": {
                "container": "wav",
                "encoding": "pcm_s16le",
                "sample_rate_hz": AUDIO_CAPTURE_RATE,
                "channels": AUDIO_CAPTURE_CHANNELS,
                "bits_per_sample": AUDIO_CAPTURE_BITS,
            },
            "received_pcm_bytes": received,
            "pcm_bytes": samples.len(),
            "wav_bytes": wav.len(),
            "expected_pcm_bytes": expected_bytes,
            "discarded_partial_frame_bytes": discarded_partial_frame_bytes,
            "truncated": duration_truncated || payload_truncated,
            "signal": {
                "nonzero_samples": nonzero_samples,
                "digital_silence": nonzero_samples == 0,
                "peak": peak,
                "rms": rms,
            },
            "host_audio_reachable": false,
            "microphone_reachable": false,
        }),
    )
    .with_audio(base64(&wav)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::test_deadline;
    use crate::vm_bridge::VmProfile;

    use crate::vm_controller::display::ScreenCapture;
    use crate::vm_controller::guest::test_support::qmp_test_directory;
    use crate::vm_controller::run_record::process_start_ticks;
    use serde_json::{json, Value};
    use std::{
        io::{BufRead, BufReader, Write},
        os::unix::net::UnixListener,
        sync::{atomic::AtomicUsize, Arc, Mutex},
        time::Duration,
    };

    #[test]
    fn recording_frames_fit_the_model_visible_box_without_changing_their_shape() {
        let source = (0_u8..32).collect::<Vec<_>>();
        let (width, height, fitted) = fit_recording_frame(4, 2, source.clone(), 2, 2);
        assert_eq!((width, height), (2, 1));
        assert_eq!(fitted, [&source[0..4], &source[8..12]].concat());

        let (width, height, untouched) = fit_recording_frame(4, 2, source.clone(), 8, 8);
        assert_eq!((width, height), (4, 2));
        assert_eq!(untouched, source);
    }

    #[test]
    fn a_recording_samples_after_returning_from_its_synchronous_first_frame() {
        let scratch = qmp_test_directory();
        let socket = scratch.path().join("qmp.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        listener.set_nonblocking(true).unwrap();
        let captures = Arc::new(AtomicUsize::new(0));
        let server_captures = Arc::clone(&captures);
        let server = std::thread::spawn(move || {
            let deadline = test_deadline(Duration::from_secs(2));
            for frame in 0..2_u8 {
                let (mut stream, _) = loop {
                    match listener.accept() {
                        Ok(connection) => break connection,
                        Err(error)
                            if error.kind() == std::io::ErrorKind::WouldBlock
                                && seeddesk_test_seal::hang_guard::now() < deadline =>
                        {
                            let _ = seeddesk_wait::ready(
                                &listener,
                                seeddesk_wait::Interest::Readable,
                                &|| seeddesk_test_seal::hang_guard::remaining(deadline),
                            );
                        }
                        Err(error) => {
                            panic!("the fake QMP server did not receive frame {frame}: {error}")
                        }
                    }
                };
                writeln!(stream, "{}", json!({"QMP": {}})).unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert_eq!(
                    serde_json::from_str::<Value>(&line).unwrap()["execute"],
                    "qmp_capabilities"
                );
                writeln!(stream, "{}", json!({"return": {}})).unwrap();
                line.clear();
                reader.read_line(&mut line).unwrap();
                let request: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(request["execute"], "screendump");
                let path = request["arguments"]["filename"].as_str().unwrap();
                let mut ppm = b"P6\n2 1\n255\n".to_vec();
                ppm.extend_from_slice(&[frame, 2, 3, frame, 5, 6]);
                seeddesk_atomic_file::write(path, ppm).unwrap();
                server_captures.store(usize::from(frame) + 1, std::sync::atomic::Ordering::Release);
                writeln!(stream, "{}", json!({"return": {}})).unwrap();
            }
        });
        let pid = std::process::id();
        let mut recording = ScreenRecording::new(ScreenRecordingSpec {
            duration_ms: 500,
            frames_per_second: 2,
            output: 0,
        });
        recording
            .trigger(ScreenCapture {
                qemu_pid: pid,
                qemu_start_ticks: process_start_ticks(pid).unwrap(),
                qmp: socket,
                qmp_lock: Arc::new(Mutex::new(())),
                work: scratch.path().to_owned(),
                profile: VmProfile::Normal,
            })
            .unwrap();
        assert_eq!(
            captures.load(std::sync::atomic::Ordering::Acquire),
            1,
            "triggering returns only after the pre-interaction frame exists"
        );
        let completed = recording.finish().unwrap();
        server.join().unwrap();
        assert_eq!(completed.frames.len(), 2);
        assert_eq!(&completed.frames[0].rgba[..4], &[0, 2, 3, 255]);
        assert_eq!(&completed.frames[1].rgba[..4], &[1, 2, 3, 255]);
        assert!(completed.frames[1].captured_ms >= 400);
        assert!(completed.elapsed_ms >= 400);
    }

    #[test]
    fn frame_capture_schedule_is_ordered_and_audio_reports_signal_and_silence() {
        let schedule = frame_capture_schedule(2_000, 4);
        assert_eq!(schedule.len(), 8);
        assert_eq!(schedule[0], Duration::ZERO);
        assert_eq!(schedule[7], Duration::from_millis(1_750));
        assert!(schedule.windows(2).all(|pair| pair[0] < pair[1]));

        let silence = vec![0_u8; 16];
        assert_eq!(pcm_signal(&silence), (0, 0.0, 0.0));
        let signal = [1_i16, -2, i16::MAX]
            .into_iter()
            .flat_map(i16::to_le_bytes)
            .collect::<Vec<_>>();
        let (nonzero, peak, rms) = pcm_signal(&signal);
        assert_eq!(nonzero, 3);
        assert!(peak > 0.99);
        assert!(rms > 0.0);
        let wav = pcm_wav(&signal).unwrap();
        assert_eq!(&wav[..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(&wav[44..], signal);
    }
}
