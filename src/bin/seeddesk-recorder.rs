use std::{
    env,
    ffi::{CString, OsStr, OsString},
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        io::{AsFd, AsRawFd, FromRawFd},
    },
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, ExitCode, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

#[path = "seeddesk-recorder/monotonic_video.rs"]
mod monotonic_video;

#[path = "seeddesk-recorder/native_audio.rs"]
mod native_audio;

#[path = "seeddesk-recorder/h264.rs"]
mod h264;

#[path = "seeddesk-recorder/encoder_start.rs"]
mod encoder_start;

#[cfg(all(test, feature = "harness-clock"))]
#[path = "seeddesk-recorder/timing_tests.rs"]
mod timing_tests;

#[cfg(any(feature = "fault-injection", all(test, feature = "harness-clock")))]
#[path = "seeddesk-recorder/encoder_observation.rs"]
mod encoder_observation;

#[cfg(all(test, feature = "harness-clock"))]
#[path = "seeddesk-recorder/native_tests.rs"]
mod native_tests;

use anyhow::{bail, Context, Result};
use h264::H264Encoder;
use seeddesk::build_id;
use seeddesk::desktop_protocol::{
    CaptureFinishFailure, CaptureFinishStatus, DesktopCaptureAudioLoss, DesktopCaptureAudioSource,
};
use seeddesk::spawner::{ChildCommand, ChildValue, Program, Slot, SlotRange};

const FFMPEG: &str = "/usr/bin/ffmpeg";
const FFPROBE: &str = "/usr/bin/ffprobe";
// Both H.264 VUI and MP4 describe the samples we actually encode. Stream-copy
// finalization inherits these tags, without reinterpreting the captured prefix.
const VIDEO_COLOR_ARGUMENTS: [&str; 8] = [
    "-color_primaries",
    "bt709",
    "-color_trc",
    "bt709",
    "-colorspace",
    "bt709",
    "-color_range",
    "tv",
];
/// FFmpeg 9 overrides stream color options with frame tags that scale leaves unset, causing
/// incomplete tags.
const BT709_RGB_TO_YUV: &str =
    "scale=in_range=pc:out_range=tv:out_color_matrix=bt709,format=yuv420p,\
     setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv";
const MAX_FRAME_BYTES: usize = 64 * 1024;
const MAX_FILENAME_BYTES: usize = 180;
const MAX_DEVICE_NAME_BYTES: usize = 512;
const MAX_SIDECAR_BYTES: u64 = 4096;
/// Mirrored by RECORDING_SIDECAR_VERSION in the desktop; bump both when sidecar schema changes.
const SIDECAR_VERSION: u32 = 3;
const DRAFT_DIRECTORY: [&str; 4] = [".local", "state", "seeddesk", "recordings"];
const CAPTURE_AUDIO_RATE: u32 = 48_000;
const CAPTURE_AUDIO_CHANNELS: u32 = 2;
const CAPTURE_AUDIO_SAMPLE_BYTES: u64 = 2;
const CAPTURE_STOP_POLL: i32 = 20;
/// FFmpeg timestamps are signed microseconds; these milliseconds fit exactly.
const MAX_MEDIA_MILLIS: u64 = (i64::MAX / 1000) as u64;
/// Limit work spent manufacturing a missing tail, never the captured prefix.
const MAX_ADDED_TAIL_MILLIS: u64 = 86_400_000;
static WORKING_RECORDING_CREATED: AtomicBool = AtomicBool::new(false);

fn main() -> ExitCode {
    let arguments = env::args_os().skip(1).collect::<Vec<_>>();
    if matches!(arguments.as_slice(), [argument] if argument == "--seeddesk-build-id") {
        println!("{}", build_id());
        return ExitCode::SUCCESS;
    }
    match run(&arguments) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            // Log only content-free failure class; error chains may leak user paths or audio server
            // IDs.
            let failure = RecordingFailure::of(&error);
            if arguments
                .first()
                .is_some_and(|argument| argument == "record")
                && WORKING_RECORDING_CREATED.load(Ordering::Acquire)
            {
                let reason = error
                    .chain()
                    .find_map(|cause| cause.downcast_ref::<io::Error>())
                    .and_then(|error| match error.kind() {
                        io::ErrorKind::StorageFull => Some(CaptureFinishFailure::Storage),
                        io::ErrorKind::PermissionDenied => Some(CaptureFinishFailure::Permission),
                        _ => None,
                    })
                    .unwrap_or(match failure {
                        RecordingFailure::RecoveryRecordFailed => {
                            CaptureFinishFailure::RecoveryRecord
                        }
                        RecordingFailure::NoVideo | RecordingFailure::EncoderFailed => {
                            CaptureFinishFailure::Media
                        }
                        _ => CaptureFinishFailure::Other,
                    });
                publish_finish_status(CaptureFinishStatus::Kept { reason });
            }
            eprintln!("recording operation failed class={}", failure.name());
            if let Some(explanation) = failure.explanation() {
                eprintln!("{explanation}");
            }
            ExitCode::from(failure as u8)
        }
    }
}

/// Content-free failure exit statuses read by the broker (stdout carries typed audio-loss reports);
/// every variant except `RecordingFailure::Operation` has a distinct status independent of recorded
/// content or destination.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum RecordingFailure {
    /// Anything not named below: arguments, paths, scratch files.
    Operation = 1,
    /// The frames stopped reaching the video encoder before the stream ended.
    FramesUndelivered = 10,
    EncoderFailed = 11,
    /// A chosen sound source could not be recorded; the video was kept.
    AudioLost = 12,
    /// The still tail that pays the recording's owed seconds was not made.
    HeldTailFailed = 13,
    /// The sound could not be joined to the video; the video was kept.
    MediaJoinFailed = 14,
    /// The encoder left no playable video at all.
    NoVideo = 15,
    RecoveryRecordFailed = 16,
    FinishKept = 17,
    /// FFmpeg offers no H.264 encoder the recorder can drive, on the GPU or
    /// in software; nothing was recorded or kept.
    NoH264Encoder = 18,
    /// The video folder could not be resolved, created or held; nothing was
    /// recorded. The desktop reads which folder and why beside the draft.
    VideoFolderUnavailable = 19,
}

impl RecordingFailure {
    fn of(error: &anyhow::Error) -> Self {
        // anyhow finds a context value as readily as a cause, at any depth.
        error
            .downcast_ref::<ClassifiedFailure>()
            .map_or(Self::Operation, |classified| classified.0)
    }

    fn name(self) -> &'static str {
        match self {
            Self::Operation => "operation",
            Self::FramesUndelivered => "frames_undelivered",
            Self::EncoderFailed => "encoder_failed",
            Self::AudioLost => "audio_lost",
            Self::HeldTailFailed => "held_tail_failed",
            Self::MediaJoinFailed => "media_join_failed",
            Self::NoVideo => "no_video",
            Self::RecoveryRecordFailed => "recovery_record_failed",
            Self::FinishKept => "finish_kept",
            Self::NoH264Encoder => "no_h264_encoder",
            Self::VideoFolderUnavailable => "video_folder_unavailable",
        }
    }

    fn explanation(self) -> Option<&'static str> {
        match self {
            Self::NoH264Encoder => Some(concat!(
                "Recording is unavailable: the FFmpeg at /usr/bin/ffmpeg has no H.264 encoder ",
                "that works on this computer. Neither the graphics card's own encoder, nor ",
                "libx264, nor a working libopenh264 started. Install an FFmpeg built with ",
                "libx264, or the real OpenH264 library in place of a placeholder such as noopenh264."
            )),
            _ => None,
        }
    }
}

#[derive(Debug)]
struct ClassifiedFailure(RecordingFailure);

impl std::fmt::Display for ClassifiedFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "the recording failed: {}", self.0.name())
    }
}

impl std::error::Error for ClassifiedFailure {}

fn classified(failure: RecordingFailure) -> anyhow::Error {
    anyhow::Error::new(ClassifiedFailure(failure))
}

fn run(arguments: &[OsString]) -> Result<()> {
    let Some(command) = arguments.first().and_then(|argument| argument.to_str()) else {
        bail!("missing recording operation");
    };
    match command {
        "record" => record(&arguments[1..]),
        "audio" => native_audio::record(&arguments[1..]),
        "save" => save(&arguments[1..]),
        _ => bail!("unknown recording operation"),
    }
}

fn record(arguments: &[OsString]) -> Result<()> {
    let [width, height, frame_rate, quality, microphone, system, output, consent_started] =
        arguments
    else {
        bail!("record requires exactly eight arguments");
    };
    let width = bounded_number(width, 2, 16_384, "width")?;
    let height = bounded_number(height, 2, 16_384, "height")?;
    let frame_rate = bounded_number(frame_rate, 1, 60, "frame rate")?;
    let quality = quality
        .to_str()
        .filter(|quality| matches!(*quality, "smaller" | "balanced" | "high"))
        .context("unsupported quality name")?;
    let (preset, crf) = match quality {
        "smaller" => ("slow", 30_u32),
        "balanced" => ("medium", 23_u32),
        "high" => ("veryfast", 18_u32),
        _ => unreachable!("the quality name was validated"),
    };
    validate_source_name(microphone)?;
    validate_source_name(system)?;
    // Overlaps FFmpeg encoder listing and GPU probing with admission due to probe latency, refusing
    // hosts without an H.264 encoder before creating any draft or working file.
    let target = h264::Target {
        width,
        height,
        frame_rate,
        quantizer: crf,
        x264_preset: preset,
    };
    #[cfg(all(test, feature = "harness-clock"))]
    let h264_encoder = native_tests::encoder_choice(target);
    #[cfg(not(all(test, feature = "harness-clock")))]
    let h264_encoder = {
        let gpu = h264::Gpu::from_environment();
        thread::spawn(move || H264Encoder::detect(gpu, target))
    };
    let output = validated_draft_path(output, false)?;
    let destination = seeddesk::recording_store::admit_video_destination(&session_home()?, &output)
        .map_err(|error| {
            if error
                .downcast_ref::<seeddesk::recording_store::VideoFolderProblem>()
                .is_some()
            {
                error.context(ClassifiedFailure(RecordingFailure::VideoFolderUnavailable))
            } else {
                error
            }
        })
        .context("admit the configured video library before recording")?;
    let h264::Choice {
        encoder: h264_encoder,
        fallback,
    } = h264_encoder
        .join()
        .map_err(|_| anyhow::anyhow!("the encoder probe panicked"))?
        .context("choose the H.264 encoder")?;
    let mut output_file = create_exclusive_draft(&output)?;
    // Measures recording duration from consent start rather than process start so launch delays
    // under load still account for every consented second, paid by the held-frame tail below.
    let consent_now = monotonic_micros_now();
    let capture_started = consent_started_instant(consent_started, consent_now);
    let audio_consent = consent_now
        .map(|now| OsString::from(effective_consent_micros(consent_started, now).to_string()));
    let mut video = CaptureScratch::new("video.mp4")?;
    video.retain_destination(&destination)?;
    WORKING_RECORDING_CREATED.store(true, Ordering::Release);
    #[cfg(any(feature = "fault-injection", all(test, feature = "harness-clock")))]
    let packet_observation = match encoder_observation::Pending::new(&video, "encoded.json") {
        Ok(observation) => observation,
        Err(error) => {
            let _ = remove_opened_regular_draft(&output, &output_file);
            return Err(error).context("prepare the encoder packet observer");
        }
    };
    let video_filter = video_filter(frame_rate);

    // Independent native Pulse readers write private PCM files on the consent sample grid so a
    // loaded video encoder cannot back-pressure Pulse into dropping audio, and Stop can disconnect
    // sources immediately without interrupting MP4 finalization.
    let mut audio_captures = Vec::new();
    let audio_lost = Arc::new(Mutex::new(Vec::<DesktopCaptureAudioLoss>::new()));
    let mut audio_watches = Vec::new();
    for (kind, source) in [
        (DesktopCaptureAudioSource::Microphone, microphone),
        (DesktopCaptureAudioSource::System, system),
    ] {
        if source.is_empty() {
            continue;
        }
        let scratch = video.companion(match kind {
            DesktopCaptureAudioSource::Microphone => "microphone.pcm",
            DesktopCaptureAudioSource::System => "system.pcm",
        })?;
        match audio_consent
            .as_deref()
            .ok_or_else(|| classified(RecordingFailure::AudioLost))
            .and_then(|consent| spawn_audio_capture(source, &scratch.file, consent))
        {
            Ok(child) => {
                // Keep child unreaped until Stop to prevent PID reuse while the watchdog may signal
                // it.
                let capture = AudioCapture {
                    scratch,
                    child: Some(child),
                };
                audio_watches.push(AudioWatch::new(
                    capture.child.as_ref().unwrap(),
                    kind,
                    &capture.scratch.file,
                )?);
                audio_captures.push(capture);
            }
            Err(_) => {
                // Preserves an empty typed slot so finalization pads with silence rather than
                // substituting the other privacy source, and reports the early audio loss after
                // preserving the usable video draft.
                publish_audio_loss(
                    &audio_lost,
                    DesktopCaptureAudioLoss {
                        source: kind,
                        from_millis: 0,
                    },
                );
                audio_captures.push(AudioCapture {
                    scratch,
                    child: None,
                });
            }
        }
    }
    let source_processes = audio_captures
        .iter()
        .filter_map(|capture| capture.child.as_ref().map(Child::id))
        .collect::<Vec<_>>();
    let stopped_after_millis = Arc::new(AtomicU64::new(0));
    let watchdog_cancelled = Arc::new(AtomicBool::new(false));
    let audio_watches = Arc::new(audio_watches);
    let watchdog = spawn_capture_stop_watchdog(
        libc::STDIN_FILENO,
        capture_started,
        source_processes.clone(),
        Arc::clone(&stopped_after_millis),
        Arc::clone(&watchdog_cancelled),
        Arc::clone(&audio_watches),
        Arc::clone(&audio_lost),
    )?;

    #[cfg(all(test, feature = "harness-clock"))]
    native_tests::before_encoder(&audio_captures)?;
    let encoding = VideoEncoding {
        video: &video,
        filter: &video_filter,
        width,
        height,
        crf,
        preset,
    };
    #[cfg(any(feature = "fault-injection", all(test, feature = "harness-clock")))]
    let started = encoding.start(h264_encoder, packet_observation);
    #[cfg(not(any(feature = "fault-injection", all(test, feature = "harness-clock"))))]
    let started = encoding.start(h264_encoder);
    let mut encoder = match started {
        Ok(encoder) => encoder,
        Err(error) => {
            mark_capture_stopped(capture_started, &source_processes, &stopped_after_millis);
            watchdog_cancelled.store(true, Ordering::Release);
            let _ = watchdog.join();
            let _ = remove_opened_regular_draft(&output, &output_file);
            return Err(error);
        }
    };
    let mut encoder_progress = FinishingProgress::new(encoder.id()).ok();
    let sink = encoder
        .stdin
        .take()
        .context("the video encoder has no frame input")?;
    // The encoder that actually made the recording, which its held tail
    // must share.
    let mut h264_encoder = h264_encoder;
    let restartable = h264_encoder.on_gpu() && fallback.is_some();
    let copy_result = {
        let started = || video.file.metadata().is_ok_and(|video| video.len() > 0);
        let restart = || -> io::Result<ChildStdin> {
            let fallback = fallback.expect("only a fallback restarts the encoder");
            let _ = encoder.kill();
            let _ = encoder.wait();
            if video.file.metadata()?.len() > 0 {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "the GPU encoder failed after it had started the recording",
                ));
            }
            #[cfg(any(feature = "fault-injection", all(test, feature = "harness-clock")))]
            let replacement = encoder_observation::Pending::new(&video, "fallback-encoded.json")
                .and_then(|observation| encoding.start(fallback, observation));
            #[cfg(not(any(feature = "fault-injection", all(test, feature = "harness-clock"))))]
            let replacement = encoding.start(fallback);
            let mut replacement = replacement.map_err(io::Error::other)?;
            let input = replacement
                .stdin
                .take()
                .ok_or_else(|| io::Error::other("the fallback encoder has no frame input"))?;
            encoder_progress = FinishingProgress::new(replacement.id()).ok();
            encoder = replacement;
            h264_encoder = fallback;
            Ok(input)
        };
        let sink = encoder_start::StartingEncoder::new(
            sink,
            monotonic_video::Layout::of(width, height, frame_rate),
            restartable.then_some((started, restart)),
        );
        let mut video_stream =
            monotonic_video::VideoStream::new(sink, width, height, frame_rate, || {
                seeddesk::clock::behaviour_since(capture_started)
            })?;
        copy_frames(&mut io::stdin().lock(), &mut video_stream)
    };

    // Watchdog catches broker pipe hangup even when the relay stalls on back-pressure; repeat
    // fail-closed stop for non-pipe test inputs and join it before any source PID can be reaped and
    // reused.
    report_ended_audio(&audio_watches, &stopped_after_millis, &audio_lost);
    mark_capture_stopped(capture_started, &source_processes, &stopped_after_millis);
    watchdog_cancelled.store(true, Ordering::Release);
    let _ = watchdog.join();
    for capture in &mut audio_captures {
        if let Some(child) = capture.child.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
    publish_finish_status(CaptureFinishStatus::SourcesClosed);
    // Observe only main thread I/O; process-wide counters would count the observer's own reads.
    let _finishing_thread = FinishingProgress::main_thread().ok();
    let status = encoder.wait().context("wait for the video encoder")?;
    drop(encoder_progress);
    finishing_progress();
    #[cfg(any(feature = "fault-injection", all(test, feature = "harness-clock")))]
    if let Err(error) = encoder.finish_observation() {
        let _ = remove_opened_regular_draft(&output, &output_file);
        return Err(error).context("finish the encoder packet observer");
    }
    let copied = match copy_result {
        Ok(copied) => copied,
        Err(error) => {
            let _ = remove_opened_regular_draft(&output, &output_file);
            return Err(error).context("read video frames from the broker");
        }
    };
    let mut ended_early = if copied.sink_error.is_some() {
        Some(RecordingFailure::FramesUndelivered)
    } else if !status.success() {
        Some(RecordingFailure::EncoderFailed)
    } else if !audio_lost.lock().unwrap().is_empty() {
        Some(RecordingFailure::AudioLost)
    } else {
        None
    };
    if h264_encoder.needs_frame_padding(width, height) && status.success() {
        match remux_visible_video(&mut video, width, height) {
            Ok(visible) => video = visible,
            Err(_) => {
                ended_early.get_or_insert(RecordingFailure::EncoderFailed);
            }
        }
    }
    let _frames_received = copied.bytes / width.saturating_mul(height).saturating_mul(4).max(1);
    finish_capture(
        &output,
        &mut output_file,
        &mut video,
        &mut audio_captures,
        CaptureFormat {
            width,
            height,
            frame_rate,
            quality,
            encoder: h264_encoder,
            preset,
            crf,
            microphone: !microphone.is_empty(),
            system: !system.is_empty(),
        },
        stopped_after_millis.load(Ordering::Acquire).max(1),
        &audio_lost,
        ended_early,
    )
}

struct CaptureFormat<'a> {
    width: u64,
    height: u64,
    frame_rate: u64,
    quality: &'a str,
    /// The prefix's encoder, which its held tail must share.
    encoder: H264Encoder,
    preset: &'a str,
    crf: u32,
    microphone: bool,
    system: bool,
}

#[allow(clippy::too_many_arguments)]
fn finish_capture(
    output: &Path,
    output_file: &mut File,
    video: &mut CaptureScratch,
    audio_captures: &mut [AudioCapture],
    format: CaptureFormat<'_>,
    consent_duration: u64,
    audio_lost: &Mutex<Vec<DesktopCaptureAudioLoss>>,
    mut ended_early: Option<RecordingFailure>,
) -> Result<()> {
    let CaptureFormat {
        width,
        height,
        frame_rate,
        quality,
        encoder,
        preset,
        crf,
        microphone,
        system,
    } = format;
    let Some(video_probe) = probed_video_file(&video.file) else {
        let _ = remove_opened_regular_draft(output, output_file);
        return Err(classified(ended_early.unwrap_or(RecordingFailure::NoVideo)))
            .context("the video encoder did not produce a recording");
    };
    let video_duration = video_probe.duration;
    let target_duration = match tail_target(video_duration, consent_duration) {
        Some(target) => target,
        None => {
            ended_early.get_or_insert(RecordingFailure::HeldTailFailed);
            video_duration
        }
    };

    // Capture sinks never block the compositor, so encoder pressure can drop frames; stream-copy
    // the prefix unchanged and append an explicit last-frame H.264 freeze (budgeted on tail
    // encoding only, while prefix copy scales with size) to preserve the consent timeline.
    let mut normalized = None;
    if target_duration.saturating_sub(video_duration) > 1_000 / frame_rate.max(1) {
        match pad_video_to_duration(
            video,
            video_probe,
            target_duration,
            (width, height, frame_rate),
            encoder,
            preset,
            crf,
        ) {
            Ok(padded) => normalized = Some(padded),
            Err(error) => {
                #[cfg(all(test, feature = "harness-clock"))]
                native_tests::held_tail_failed(&error);
                drop(error);
                ended_early.get_or_insert(RecordingFailure::HeldTailFailed);
            }
        }
    }
    let final_video = normalized.as_mut().unwrap_or(video);
    let final_video_duration = probed_file_duration(&final_video.file).unwrap_or(video_duration);

    for capture in &mut *audio_captures {
        if capture.scratch.file.metadata()?.len()
            < CAPTURE_AUDIO_SAMPLE_BYTES * u64::from(CAPTURE_AUDIO_CHANNELS)
        {
            capture.scratch.file.seek(SeekFrom::Start(0))?;
            capture.scratch.file.write_all(&[0_u8; 4])?;
        }
    }
    let mut joined = None;
    let mut join_failed = false;
    if !audio_captures.is_empty() {
        let mut working = final_video.companion("joined.mp4")?;
        match finish_recording_media(
            final_video,
            audio_captures,
            final_video_duration,
            &mut working.file,
        ) {
            Ok(()) => joined = Some(working),
            Err(_) => {
                join_failed = true;
                ended_early.get_or_insert(RecordingFailure::MediaJoinFailed);
            }
        }
    }
    let finished = joined.as_mut().unwrap_or(final_video);
    #[cfg(all(test, feature = "harness-clock"))]
    native_tests::fail_at(native_tests::FinishFault::Move)?;
    *output_file = seeddesk::recording_store::move_into_place_with(
        &finished.path,
        &finished.file,
        output,
        output_file,
        |file| {
            #[cfg(all(test, feature = "harness-clock"))]
            native_tests::fail_io_at(native_tests::FinishFault::Flush)?;
            file.sync_all()
        },
    )
    .context(ClassifiedFailure(RecordingFailure::FinishKept))?;

    let duration_millis = probed_file_duration(output_file);
    if duration_millis.is_none() {
        let _ = remove_opened_regular_draft(output, output_file);
        return Err(classified(ended_early.unwrap_or(RecordingFailure::NoVideo)))
            .context("the media encoder did not produce a recording");
    }
    let output_metadata = output_file
        .metadata()
        .context("read the completed recording inode")?;
    verify_named_regular_file(output, &output_metadata)
        .context("the completed recording was replaced before recovery metadata was written")?;
    let metadata = DraftMetadata {
        version: SIDECAR_VERSION,
        width: u32::try_from(width).unwrap_or(u32::MAX),
        height: u32::try_from(height).unwrap_or(u32::MAX),
        frames_per_second: u32::try_from(frame_rate).unwrap_or(u32::MAX),
        duration_millis: duration_millis.expect("a probed recording has a duration"),
        quality: quality.to_owned(),
        audio_lost: audio_lost.lock().unwrap().clone(),
        microphone,
        system,
        device: output_metadata.dev(),
        inode: output_metadata.ino(),
    };
    if let Err(error) = write_sidecar(output, &metadata) {
        // The recovery link stays in unfinished even when no record can be
        // written (including a full disk). Never remove the completed inode.
        return Err(error.context(ClassifiedFailure(RecordingFailure::RecoveryRecordFailed)));
    }
    verify_named_regular_file(output, &output_metadata)
        .context("the completed recording was replaced while recovery metadata was written")?;

    if !join_failed {
        finished.completed();
    }
    if let Some(failure) = ended_early {
        return Err(classified(failure))
            .context("the media encoder ended before the capture input");
    }
    Ok(())
}

fn media_command(program: &str) -> Command {
    let mut command = Command::new(program);
    // Encoder arguments, probes and media metadata are machine-readable.
    command.env("LC_ALL", "C").env("LANGUAGE", "C");
    // Align NVENC CUDA ordinals with PCI bus order across all NVIDIA GPUs.
    command
        .env("CUDA_DEVICE_ORDER", "PCI_BUS_ID")
        .env_remove("CUDA_VISIBLE_DEVICES");
    command
}

/// Converts `Command` into a `ChildCommand` preserving env and cwd; handed-over files go to
/// `SlotRange::RECORDING_FILES` slots and are named by `ChildValue::path`, never by this process's
/// FD number.
fn launch_of(command: &Command) -> ChildCommand<'static> {
    let mut launch = ChildCommand::new(Program::path(command.get_program()));
    launch.envs(env::vars_os());
    for (key, value) in command.get_envs() {
        match value {
            Some(value) => launch.env(key, value),
            None => launch.env_remove(key),
        };
    }
    launch
        .args(command.get_args())
        .current_dir(command.get_current_dir().unwrap_or(Path::new(".")));
    launch
}

fn video_filter(frame_rate: u64) -> String {
    // start_time=0 preserves late first frame offset; lutrgb applies sRGB-to-BT.709 OETF because
    // scale only changes matrix/range.
    let transfer = "st(0,if(lte(val/255,0.04045),val/255/12.92,pow((val/255+0.055)/1.055,2.4)));255*if(lt(ld(0),0.018),4.5*ld(0),1.099*pow(ld(0),0.45)-0.099)+0.5";
    format!(
        "crop=trunc(iw/2)*2:trunc(ih/2)*2,fps={frame_rate}:start_time=0,\
         format=rgb24,lutrgb=r='{transfer}':g='{transfer}':b='{transfer}',{BT709_RGB_TO_YUV}"
    )
}

#[cfg(any(feature = "fault-injection", all(test, feature = "harness-clock")))]
type VideoEncoder = encoder_observation::Encoder;
#[cfg(not(any(feature = "fault-injection", all(test, feature = "harness-clock"))))]
type VideoEncoder = Child;

struct VideoEncoding<'a> {
    video: &'a CaptureScratch,
    filter: &'a str,
    width: u64,
    height: u64,
    crf: u32,
    preset: &'a str,
}

impl VideoEncoding<'_> {
    fn start(
        &self,
        encoder: H264Encoder,
        #[cfg(any(feature = "fault-injection", all(test, feature = "harness-clock")))]
        observation: encoder_observation::Pending,
    ) -> Result<VideoEncoder> {
        let video_slot = SlotRange::RECORDING_FILES.slot(0)?;
        let child = {
            let mut command = launch_of(&video_encoder_command());
            #[cfg(any(feature = "fault-injection", all(test, feature = "harness-clock")))]
            observation.configure(&mut command);
            command.inherit(self.video.file.as_fd(), video_slot);
            command.args(["-map", "0:v:0"]);
            command.args(encoder.frame_arguments(self.width, self.height, self.filter));
            command.args(encoder.arguments(self.crf, self.preset));
            command.args(["-an", "-movflags", "+faststart", "-f", "mp4", "-y"]);
            command.arg(ChildValue::path(video_slot));
            command
                .prepare()
                .and_then(|mut encoder| {
                    encoder
                        .command()
                        .stdin(Stdio::piped())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null());
                    encoder.spawn()
                })
                .context("start the video encoder")?
        };
        #[cfg(any(feature = "fault-injection", all(test, feature = "harness-clock")))]
        let child = observation
            .attach(child, video_slot)
            .context("admit the encoder packet observer")?;
        Ok(child)
    }
}

fn video_encoder_command() -> Command {
    let mut command = media_command(FFMPEG);
    command.args([
        "-nostdin",
        "-hide_banner",
        "-loglevel",
        "error",
        "-copyts",
        "-f",
        "matroska",
        "-i",
        "pipe:0",
    ]);
    command.args(VIDEO_COLOR_ARGUMENTS);
    command
}

/// MP4 track headers retain padded input dimensions despite SPS crop; rewrite container geometry
/// before publication.
fn remux_visible_video(
    video: &mut CaptureScratch,
    width: u64,
    height: u64,
) -> Result<CaptureScratch> {
    video.file.seek(SeekFrom::Start(0))?;
    let mut visible = video.companion("visible.mp4")?;
    let input = SlotRange::RECORDING_FILES.slot(0)?;
    let output = SlotRange::RECORDING_FILES.slot(1)?;
    let mut command = launch_of(&media_command(FFMPEG));
    run_quietly(
        command
            .inherit(video.file.as_fd(), input)
            .inherit(visible.file.as_fd(), output)
            .args([
                "-nostdin",
                "-hide_banner",
                "-loglevel",
                "error",
                "-copyts",
                "-i",
            ])
            .arg(ChildValue::path(input))
            .args([
                "-map",
                "0:v:0",
                "-c:v",
                "copy",
                "-an",
                "-movflags",
                "+faststart",
                "-f",
                "mp4",
                "-y",
            ])
            .arg(ChildValue::path(output)),
        "small recording track geometry",
    )?;
    declare_visible_dimensions(&mut visible.file, width, height)?;
    // Sync corrected container before renaming over padded one so recovery cannot pick stale
    // geometry by equal duration.
    visible.file.sync_all()?;
    File::open(video.room())?.sync_all()?;
    fs::rename(&visible.path, &video.path)?;
    visible.path.clone_from(&video.path);
    Ok(visible)
}

/// Correct only our own completed, single-video-track FFmpeg container. Box
/// traversal seeks over sample tables and media instead of loading a long
/// recording into memory; the encoded samples and their timing stay untouched.
fn declare_visible_dimensions(file: &mut File, width: u64, height: u64) -> Result<()> {
    use std::ops::Range;
    fn child(file: &mut File, parent: Range<u64>, kind: &[u8; 4]) -> Result<Range<u64>> {
        let mut position = parent.start;
        for _ in 0..128 {
            if position == parent.end {
                break;
            }
            anyhow::ensure!(
                parent.end.saturating_sub(position) >= 8,
                "truncated movie box"
            );
            file.seek(SeekFrom::Start(position))?;
            let mut header = [0; 8];
            file.read_exact(&mut header)?;
            let size = u32::from_be_bytes(header[..4].try_into().unwrap());
            let (size, header_size) = match size {
                0 => (parent.end - position, 8),
                1 => {
                    anyhow::ensure!(parent.end - position >= 16, "truncated large movie box");
                    let mut large = [0; 8];
                    file.read_exact(&mut large)?;
                    (u64::from_be_bytes(large), 16)
                }
                size => (u64::from(size), 8),
            };
            let end = position
                .checked_add(size)
                .context("movie box length overflow")?;
            anyhow::ensure!(
                size >= header_size && end <= parent.end,
                "invalid movie box length"
            );
            if &header[4..] == kind {
                return Ok(position + header_size..end);
            }
            position = end;
        }
        bail!("working movie has no {kind:?} box");
    }
    anyhow::ensure!(
        (2..=16_384).contains(&width) && (2..=16_384).contains(&height),
        "invalid visible movie size"
    );
    let size = file.metadata()?.len();
    let moov = child(file, 0..size, b"moov")?;
    let trak = child(file, moov, b"trak")?;
    let tkhd = child(file, trak.clone(), b"tkhd")?;
    let mdia = child(file, trak, b"mdia")?;
    let minf = child(file, mdia, b"minf")?;
    let stbl = child(file, minf, b"stbl")?;
    let stsd = child(file, stbl, b"stsd")?;
    anyhow::ensure!(
        stsd.end - stsd.start >= 8 && tkhd.end - tkhd.start >= 84,
        "short movie declarations"
    );
    file.seek(SeekFrom::Start(tkhd.start))?;
    let mut version = [0];
    file.read_exact(&mut version)?;
    let track_length = match version[0] {
        0 => 84,
        1 => 96,
        _ => bail!("unknown movie track declaration"),
    };
    anyhow::ensure!(
        tkhd.end - tkhd.start == track_length,
        "unexpected movie track declaration length"
    );
    file.seek(SeekFrom::Start(stsd.start + 4))?;
    let mut count = [0; 4];
    file.read_exact(&mut count)?;
    anyhow::ensure!(
        u32::from_be_bytes(count) == 1,
        "unexpected movie sample descriptions"
    );
    let avc = child(file, stsd.start + 8..stsd.end, b"avc1")?;
    anyhow::ensure!(avc.end - avc.start >= 78, "short AVC sample description");
    let visible = (
        u32::try_from(width / 2 * 2)?,
        u32::try_from(height / 2 * 2)?,
    );
    let padded = (visible.0.max(16), visible.1.max(16));
    file.seek(SeekFrom::Start(avc.start + 24))?;
    let mut dimensions = [0; 4];
    file.read_exact(&mut dimensions)?;
    let stored = (
        u32::from(u16::from_be_bytes(dimensions[..2].try_into().unwrap())),
        u32::from(u16::from_be_bytes(dimensions[2..].try_into().unwrap())),
    );
    anyhow::ensure!(
        stored == visible || stored == padded,
        "unexpected AVC geometry"
    );
    file.seek(SeekFrom::Start(tkhd.end - 8))?;
    let mut track = [0; 8];
    file.read_exact(&mut track)?;
    let stored_track = (
        u32::from_be_bytes(track[..4].try_into().unwrap()),
        u32::from_be_bytes(track[4..].try_into().unwrap()),
    );
    anyhow::ensure!(
        stored_track == (visible.0 << 16, visible.1 << 16)
            || stored_track == (padded.0 << 16, padded.1 << 16),
        "unexpected movie track geometry"
    );
    file.seek(SeekFrom::Start(tkhd.end - 8))?;
    file.write_all(&(visible.0 << 16).to_be_bytes())?;
    file.write_all(&(visible.1 << 16).to_be_bytes())?;
    file.seek(SeekFrom::Start(avc.start + 24))?;
    file.write_all(&(visible.0 as u16).to_be_bytes())?;
    file.write_all(&(visible.1 as u16).to_be_bytes())?;
    Ok(())
}

/// A durable working file. Only a successful completion retires its room.
struct CaptureScratch(seeddesk::recording_store::Scratch);
impl std::ops::Deref for CaptureScratch {
    type Target = seeddesk::recording_store::Scratch;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
impl std::ops::DerefMut for CaptureScratch {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}
impl CaptureScratch {
    fn new(kind: &str) -> Result<Self> {
        let parent = draft_directory()?;
        prepare_private_draft_directory(&parent)?;
        Ok(Self(seeddesk::recording_store::Scratch::new_in(
            &parent, kind,
        )?))
    }
    fn companion(&self, kind: &str) -> Result<Self> {
        Ok(Self(self.0.companion(kind)?))
    }
}

struct AudioWatch {
    pidfd: std::os::fd::OwnedFd,
    file: File,
    source: DesktopCaptureAudioSource,
}

impl AudioWatch {
    fn new(child: &Child, source: DesktopCaptureAudioSource, file: &File) -> Result<Self> {
        // SAFETY: pidfd_open returns a new owned descriptor for this unreaped
        // child; flags zero is the kernel's defined interface.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, child.id(), 0) };
        if fd < 0 {
            return Err(io::Error::last_os_error()).context("watch the audio reader");
        }
        Ok(Self {
            // SAFETY: the successful syscall transferred this descriptor.
            pidfd: unsafe { std::os::fd::OwnedFd::from_raw_fd(fd as i32) },
            file: file.try_clone()?,
            source,
        })
    }

    fn report_loss(&self, stopped: &AtomicU64, lost: &Mutex<Vec<DesktopCaptureAudioLoss>>) {
        if stopped.load(Ordering::Acquire) == 0 {
            publish_audio_loss(
                lost,
                DesktopCaptureAudioLoss {
                    source: self.source,
                    // The normalized file already contains its leading gap.
                    from_millis: audio_sample_millis(
                        self.file.metadata().map(|m| m.len()).unwrap_or(0),
                    ),
                },
            );
        }
    }
}

fn report_ended_audio(
    audio: &[AudioWatch],
    stopped: &AtomicU64,
    lost: &Mutex<Vec<DesktopCaptureAudioLoss>>,
) {
    // Poll unreaped readers before killing them so Stop races are not misreported as source
    // failures.
    for watch in audio {
        let mut descriptor = libc::pollfd {
            fd: watch.pidfd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: the watch owns this descriptor and the array has one entry.
        let ready = unsafe { libc::poll(&mut descriptor, 1, 0) };
        if ready > 0 && descriptor.revents & libc::POLLIN != 0 {
            watch.report_loss(stopped, lost);
        }
    }
}

fn audio_sample_millis(bytes: u64) -> u64 {
    u64::try_from(
        u128::from(bytes) * 1000
            / (u128::from(CAPTURE_AUDIO_RATE)
                * u128::from(CAPTURE_AUDIO_CHANNELS)
                * u128::from(CAPTURE_AUDIO_SAMPLE_BYTES)),
    )
    .expect("a PCM duration fits a u64")
}

fn publish_audio_loss(lost: &Mutex<Vec<DesktopCaptureAudioLoss>>, loss: DesktopCaptureAudioLoss) {
    let mut lost = lost.lock().unwrap();
    if lost.iter().any(|previous| previous.source == loss.source) {
        return;
    }
    lost.push(loss);
    // This pipe carries a typed report, never a device name or user content.
    let mut output = io::stdout().lock();
    if let Ok(record) = serde_json::to_string(&loss) {
        let _ = writeln!(output, "{record}");
        let _ = output.flush();
    }
}

struct AudioCapture {
    scratch: CaptureScratch,
    child: Option<Child>,
}

impl Drop for AudioCapture {
    fn drop(&mut self) {
        if let Some(child) = self.child.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn spawn_audio_capture(source: &OsStr, scratch: &File, consent: &OsStr) -> Result<Child> {
    native_audio::spawn(&native_audio::command(source, consent, scratch)?)
        .context("start an opted-in native audio source")
}

/// The furthest back a consent can have begun before this program ran. A
/// launch does not take longer than this; a value further back is a clock
/// that is not the one this program reads, and is ignored.
const CONSENT_LAUNCH_LIMIT: Duration = Duration::from_secs(120);

fn monotonic_micros_now() -> Option<u64> {
    // Behaviour time: the consent stamp and every frame's timestamp are
    // moments of the recording the product writes, and the generation stamps
    // the consent on the same clock. A reading of zero is one that failed.
    let now = seeddesk::clock::behaviour_monotonic();
    (!now.is_zero())
        .then(|| u64::try_from(now.as_micros()).ok())
        .flatten()
}

/// Parses the generation's `CLOCK_MONOTONIC` microsecond consent stamp; empty, future, or
/// older-than-launch-limit values indicate a missing/foreign clock and fall back to `now` (matching
/// pre-slot behavior).
fn consent_started_instant(argument: &OsStr, now_micros: Option<u64>) -> Instant {
    consent_started_instant_at(argument, now_micros, seeddesk::clock::behaviour())
}

fn effective_consent_micros(argument: &OsStr, now_micros: u64) -> u64 {
    argument
        .to_str()
        .and_then(|text| text.parse::<u64>().ok())
        .filter(|consent| {
            now_micros
                .checked_sub(*consent)
                .is_some_and(|behind| Duration::from_micros(behind) <= CONSENT_LAUNCH_LIMIT)
        })
        .unwrap_or(now_micros)
}

fn consent_started_instant_at(argument: &OsStr, now_micros: Option<u64>, now: Instant) -> Instant {
    let Some(now_micros) = now_micros else {
        return now;
    };
    let behind = Duration::from_micros(now_micros - effective_consent_micros(argument, now_micros));
    now.checked_sub(behind).unwrap_or(now)
}

fn elapsed_capture_millis(started: Instant) -> u64 {
    u64::try_from(seeddesk::clock::behaviour_since(started).as_millis())
        .ok()
        .filter(|millis| *millis <= MAX_MEDIA_MILLIS)
        .unwrap_or(MAX_MEDIA_MILLIS)
        .max(1)
}

fn mark_capture_stopped(started: Instant, source_processes: &[u32], stopped: &AtomicU64) {
    let elapsed = elapsed_capture_millis(started);
    let _ = stopped.compare_exchange(0, elapsed, Ordering::AcqRel, Ordering::Acquire);
    for process in source_processes {
        // SAFETY: every PID is retained by an unreaped Child until after the
        // watchdog has joined. ESRCH is an already-exited source; no PID can
        // be reused while its zombie still belongs to this process.
        unsafe {
            libc::kill(*process as libc::pid_t, libc::SIGKILL);
        }
    }
}

/// Waits until every still-open audio reader pidfd reports exit. Returns true
/// only when every reader is confirmed exited, so a poll failure never claims
/// sources closed prematurely.
fn wait_for_audio_readers(descriptors: &mut [libc::pollfd]) -> bool {
    for descriptor in descriptors.iter_mut() {
        descriptor.events = libc::POLLIN;
        descriptor.revents = 0;
    }
    while descriptors.iter().any(|descriptor| descriptor.fd >= 0) {
        // SAFETY: every non-negative descriptor is an AudioWatch pidfd held
        // live by the watchdog thread for the entire wait, and the slice is
        // passed with its exact length.
        let result = unsafe {
            libc::poll(
                descriptors.as_mut_ptr(),
                descriptors.len() as libc::nfds_t,
                -1,
            )
        };
        if result < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return false;
        }
        for descriptor in descriptors.iter_mut() {
            if descriptor.fd < 0 {
                continue;
            }
            if descriptor.revents & libc::POLLIN != 0 {
                descriptor.fd = -1;
            } else if descriptor.revents & (libc::POLLERR | libc::POLLNVAL) != 0 {
                return false;
            }
        }
    }
    true
}

/// Watches the broker pipe's lifecycle and each selected audio reader. POLLHUP is observable even while
/// the relay is back-pressured writing a partial video frame, so Stop and Lock
/// disconnect every sensitive source without waiting for an encoder.
fn spawn_capture_stop_watchdog(
    input: libc::c_int,
    started: Instant,
    source_processes: Vec<u32>,
    stopped: Arc<AtomicU64>,
    cancelled: Arc<AtomicBool>,
    audio: Arc<Vec<AudioWatch>>,
    audio_lost: Arc<Mutex<Vec<DesktopCaptureAudioLoss>>>,
) -> Result<thread::JoinHandle<()>> {
    thread::Builder::new()
        .name("seeddesk-recording-consent".to_owned())
        .spawn(move || {
            let mut descriptors = vec![libc::pollfd {
                fd: input,
                events: 0,
                revents: 0,
            }];
            descriptors.extend(audio.iter().map(|watch| libc::pollfd {
                fd: watch.pidfd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            }));
            while !cancelled.load(Ordering::Acquire) {
                // SAFETY: all descriptors are live for this watchdog and the
                // poll array is passed with its exact length.
                let result = unsafe {
                    libc::poll(
                        descriptors.as_mut_ptr(),
                        descriptors.len() as libc::nfds_t,
                        CAPTURE_STOP_POLL,
                    )
                };
                for (watch, descriptor) in audio.iter().zip(&mut descriptors[1..]) {
                    if descriptor.revents & libc::POLLIN != 0 {
                        watch.report_loss(&stopped, &audio_lost);
                        descriptor.fd = -1;
                    }
                }
                if result < 0 {
                    if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    mark_capture_stopped(started, &source_processes, &stopped);
                    break;
                }
                if descriptors[0].revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
                    mark_capture_stopped(started, &source_processes, &stopped);
                    if wait_for_audio_readers(&mut descriptors[1..]) {
                        publish_finish_status(CaptureFinishStatus::SourcesClosed);
                        #[cfg(all(test, feature = "harness-clock"))]
                        let _ = native_tests::sources_closed();
                    }
                    break;
                }
            }
        })
        .context("start the capture consent watchdog")
}

fn run_quietly(command: &ChildCommand<'_>, operation: &'static str) -> Result<()> {
    let mut child = command
        .prepare()
        .and_then(|mut command| {
            command
                .command()
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            command.spawn()
        })
        .with_context(|| format!("run {operation}"))?;
    let progress = FinishingProgress::new(child.id()).ok();
    let status = child
        .wait()
        .with_context(|| format!("wait for {operation}"))?;
    drop(progress);
    finishing_progress();
    if !status.success() {
        bail!("{operation} failed");
    }
    Ok(())
}

/// Extracts only the actual final display-order frame. The PNG is private
/// decoded-video scratch, with the source transfer, not a broker screenshot.
fn extract_last_frame(video: &mut CaptureScratch, source: VideoProbe) -> Result<CaptureScratch> {
    let video_duration = source.duration;
    video.file.seek(SeekFrom::Start(0))?;
    let last_frame = video.companion("last.png")?;
    let (video_slot, last_slot) = (
        SlotRange::RECORDING_FILES.slot(0)?,
        SlotRange::RECORDING_FILES.slot(1)?,
    );
    let mut extraction = launch_of(&media_command(FFMPEG));
    extraction
        .inherit(video.file.as_fd(), video_slot)
        .inherit(last_frame.file.as_fd(), last_slot)
        .args(["-nostdin", "-hide_banner", "-loglevel", "error"]);
    if video_duration > 100 {
        extraction.args(["-sseof", "-0.100"]);
    }
    // Image update mode overwrites the same scratch PNG through EOF, so the
    // tail holds the last display-order image, including a final-frame change.
    extraction.arg("-i").arg(ChildValue::path(video_slot));
    if source.color == VideoColor::Bt709 {
        // This private image holds BT.709-transfer RGB, not canonical sRGB.
        // Undo only matrix/range, and explicitly retain its transfer metadata.
        extraction.args([
            "-vf",
            "scale=in_color_matrix=bt709:in_range=tv:out_range=pc,format=rgb24",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
            "-colorspace",
            "rgb",
            "-color_range",
            "pc",
        ]);
    }
    // Legacy untagged drafts keep the original decoder/conversion defaults.
    extraction.args([
        "-c:v",
        "png",
        "-fps_mode",
        "passthrough",
        "-update",
        "1",
        "-f",
        "image2",
        "-y",
    ]);
    extraction.arg(ChildValue::path(last_slot));
    run_quietly(&extraction, "last-frame extraction")?;
    if last_frame.file.metadata()?.len() == 0 {
        bail!("last-frame extraction produced no image");
    }

    Ok(last_frame)
}

fn pad_video_to_duration(
    video: &mut CaptureScratch,
    source: VideoProbe,
    target_duration: u64,
    (width, height, frame_rate): (u64, u64, u64),
    encoder: H264Encoder,
    preset: &str,
    crf: u32,
) -> Result<CaptureScratch> {
    let video_duration = source.duration;
    let padding = target_duration.saturating_sub(video_duration);
    if padding == 0 {
        bail!("video padding is empty");
    }
    video.file.seek(SeekFrom::Start(0))?;

    let mut last_frame = extract_last_frame(video, source)?;
    last_frame.file.seek(SeekFrom::Start(0))?;
    let mut held_tail = video.companion("tail.mp4")?;
    let (last_slot, tail_slot) = (
        SlotRange::RECORDING_FILES.slot(0)?,
        SlotRange::RECORDING_FILES.slot(1)?,
    );
    // Disable B-frame delay on the held tail so its DTS cannot overlap a one-frame prefix and
    // shorten duration.
    let mut tail = launch_of(&media_command(FFMPEG));
    run_quietly(
        tail.inherit(last_frame.file.as_fd(), last_slot)
            .inherit(held_tail.file.as_fd(), tail_slot)
            .args([
                "-nostdin",
                "-hide_banner",
                "-loglevel",
                "error",
                "-loop",
                "1",
                "-framerate",
                &frame_rate.to_string(),
                "-f",
                "image2",
                "-c:v",
                "png",
                "-i",
            ])
            .arg(ChildValue::path(last_slot))
            .args(["-t", &format_seconds(padding)])
            .args(encoder.frame_arguments(
                width,
                height,
                &format!(
                    "fps={frame_rate},{}",
                    match source.color {
                        VideoColor::Bt709 => BT709_RGB_TO_YUV,
                        VideoColor::Legacy => "format=yuv420p",
                    }
                ),
            ))
            .args(encoder.arguments(crf, preset))
            .args([
                "-bf",
                "0",
                "-an",
                "-movflags",
                "+faststart",
                "-f",
                "mp4",
                "-y",
            ])
            .args(
                match source.color {
                    VideoColor::Bt709 => VIDEO_COLOR_ARGUMENTS.as_slice(),
                    VideoColor::Legacy => &[],
                }
                .iter()
                .copied(),
            )
            .arg(ChildValue::path(tail_slot)),
        "held-frame tail encoding",
    )?;

    held_tail.file.seek(SeekFrom::Start(0))?;
    // The concatenation reads the list, and the list names the prefix and
    // the tail by the slots this launch hands them over at.
    let slot = |index| SlotRange::RECORDING_FILES.slot(index);
    let (list_slot, video_slot, tail_slot, normalized_slot) =
        (slot(0)?, slot(1)?, slot(2)?, slot(3)?);
    let mut list = video.companion("concat.txt")?;
    for slot in [video_slot, tail_slot] {
        let path = ChildValue::path(slot).render();
        writeln!(list.file, "file '{}'", path.to_string_lossy())?;
    }
    list.file.seek(SeekFrom::Start(0))?;
    let mut normalized = video.companion("normalized.mp4")?;
    let mut concatenation = launch_of(&media_command(FFMPEG));
    concatenation
        .inherit(list.file.as_fd(), list_slot)
        .inherit(video.file.as_fd(), video_slot)
        .inherit(held_tail.file.as_fd(), tail_slot)
        .inherit(normalized.file.as_fd(), normalized_slot);
    run_quietly(
        concatenation
            .args([
                "-nostdin",
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "concat",
                "-safe",
                "0",
                "-i",
            ])
            .arg(ChildValue::path(list_slot))
            .args([
                "-map",
                "0:v:0",
                "-c",
                "copy",
                "-an",
                "-movflags",
                "+faststart",
                "-f",
                "mp4",
                "-y",
            ])
            .arg(ChildValue::path(normalized_slot)),
        "held-frame concatenation",
    )?;
    if encoder.needs_frame_padding(width, height) {
        // Concatenation creates another MP4 header from the coded dimensions.
        // Keep the same visible geometry as the prefix without changing samples.
        declare_visible_dimensions(&mut normalized.file, width, height)?;
    }
    let normalized_duration =
        probed_file_duration(&normalized.file).context("read the normalized video duration")?;
    let tolerance = 1_000 / frame_rate.max(1);
    if normalized_duration.saturating_add(tolerance) < target_duration {
        bail!(
            "the held-frame tail duration {normalized_duration} ms did not reach \
             the capture stop boundary {target_duration} ms"
        );
    }
    Ok(normalized)
}

fn copy_scratch_to_output(video: &mut CaptureScratch, output: &mut File) -> Result<()> {
    video.file.seek(SeekFrom::Start(0))?;
    output.set_len(0)?;
    output.seek(SeekFrom::Start(0))?;
    #[cfg(all(test, feature = "harness-clock"))]
    native_tests::fail_at(native_tests::FinishFault::Copy)?;
    io::copy(&mut video.file, output).context("copy the completed video draft")?;
    output.flush().context("flush the completed video draft")
}

fn finish_recording_media(
    video: &mut CaptureScratch,
    audio: &mut [AudioCapture],
    duration_millis: u64,
    output: &mut File,
) -> Result<()> {
    if audio.is_empty() {
        return copy_scratch_to_output(video, output);
    }
    video.file.seek(SeekFrom::Start(0))?;
    output.set_len(0)?;
    output.seek(SeekFrom::Start(0))?;
    for capture in audio.iter_mut() {
        capture.scratch.file.seek(SeekFrom::Start(0))?;
    }
    let slots = SlotRange::RECORDING_FILES.slots(audio.len() + 2)?;
    let files = std::iter::once(&video.file)
        .chain(audio.iter().map(|capture| &capture.scratch.file))
        .chain(std::iter::once(&*output));
    let mut command = seeddesk::recording_store::join_command(
        ChildValue::path(slots[0]),
        &slots[1..=audio.len()]
            .iter()
            .map(|slot| ChildValue::path(*slot))
            .collect::<Vec<_>>(),
        duration_millis,
        ChildValue::path(slots[audio.len() + 1]),
    )?;
    for (file, slot) in files.zip(&slots) {
        command.inherit(file.as_fd(), *slot);
    }
    run_quietly(&command, "audio/video finalization")
}

/// Drain broker pipe until stop even if encoder exits early, preventing compositor stall.
struct CopiedFrames {
    bytes: u64,
    sink_error: Option<io::Error>,
}

fn copy_frames(source: &mut impl Read, sink: &mut impl Write) -> io::Result<CopiedFrames> {
    let mut buffer = [0_u8; MAX_FRAME_BYTES];
    let mut sink_failed = None;
    let mut total = 0_u64;
    loop {
        let read = source.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        total = total.saturating_add(u64::try_from(read).unwrap_or(u64::MAX));
        if sink_failed.is_none() {
            if let Err(error) = sink.write_all(&buffer[..read]) {
                sink_failed = Some(error);
            }
        }
    }
    Ok(CopiedFrames {
        bytes: total,
        sink_error: sink_failed,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VideoColor {
    /// New recordings: sRGB source deliberately converted to limited BT.709.
    Bt709,
    /// Pre-color-contract H.264 drafts: preserve the original implicit path.
    Legacy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct VideoProbe {
    duration: u64,
    color: VideoColor,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct VideoProbeFields {
    codec_name: String,
    pix_fmt: String,
    color_range: Option<String>,
    color_space: Option<String>,
    color_transfer: Option<String>,
    color_primaries: Option<String>,
}

#[derive(serde::Deserialize)]
struct ProbeFields {
    streams: Vec<VideoProbeFields>,
    format: ProbeDuration,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ProbeDuration {
    duration: String,
}

#[cfg(test)]
fn probed_video(path: &str) -> Option<VideoProbe> {
    probed_media(launch_of(&media_command(FFPROBE)), path.into())
}

fn probed_video_file(file: &File) -> Option<VideoProbe> {
    let slot = SlotRange::RECORDING_FILES.slot(0).ok()?;
    let mut probe = launch_of(&media_command(FFPROBE));
    probe.inherit(file.as_fd(), slot);
    probed_media(probe, ChildValue::path(slot))
}

/// [`probed_video_file`] for an encoder's start probe, which reports no
/// finishing progress: no recording is finishing.
fn probed_video_file_quietly(file: &File) -> Option<VideoProbe> {
    let slot = SlotRange::RECORDING_FILES.slot(0).ok()?;
    let mut probe = launch_of(&media_command(FFPROBE));
    probe.inherit(file.as_fd(), slot);
    probed_media_reporting(probe, ChildValue::path(slot), false)
}

/// Only fixed machine fields are requested. Cap the pipe read itself, not just
/// the subsequent parse, so neither metadata nor a failed probe can grow memory.
fn probed_media(probe: ChildCommand<'_>, input: ChildValue) -> Option<VideoProbe> {
    probed_media_reporting(probe, input, true)
}

fn probed_media_reporting(
    mut probe: ChildCommand<'_>,
    input: ChildValue,
    report_progress: bool,
) -> Option<VideoProbe> {
    const LIMIT: u64 = 1024;
    probe
        .args([
            "-v", "error", "-select_streams", "v:0", "-show_entries",
            "stream=codec_name,pix_fmt,color_range,color_space,color_transfer,color_primaries:format=duration",
            "-of", "json",
        ])
        .arg(input);
    let mut probe = probe.prepare().ok()?;
    probe
        .command()
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped());
    let mut child = probe.spawn().ok()?;
    let progress = report_progress
        .then(|| FinishingProgress::new(child.id()).ok())
        .flatten();
    let mut bytes = Vec::new();
    let read = child.stdout.take()?.take(LIMIT + 1).read_to_end(&mut bytes);
    if read.is_err() || bytes.len() > LIMIT as usize {
        let _ = child.kill();
    }
    let status = child.wait().ok()?;
    drop(progress);
    if report_progress {
        finishing_progress();
    }
    if read.is_err() {
        return None;
    }
    video_from_probe(status.success(), &bytes)
}

#[cfg(test)]
fn probed_duration(path: &str) -> Option<u64> {
    probed_video(path).map(|probe| probe.duration)
}

fn probed_file_duration(file: &File) -> Option<u64> {
    probed_video_file(file).map(|probe| probe.duration)
}

fn video_from_probe(success: bool, bytes: &[u8]) -> Option<VideoProbe> {
    if !success || bytes.len() > 1024 {
        return None;
    }
    let fields: ProbeFields = serde_json::from_slice(bytes).ok()?;
    let [stream] = fields.streams.as_slice() else {
        return None;
    };
    if stream.codec_name != "h264" || stream.pix_fmt != "yuv420p" {
        return None;
    }
    let tags = [
        stream.color_primaries.as_deref(),
        stream.color_transfer.as_deref(),
        stream.color_space.as_deref(),
        stream.color_range.as_deref(),
    ];
    let color = if tags == [Some("bt709"), Some("bt709"), Some("bt709"), Some("tv")] {
        VideoColor::Bt709
    } else if tags.iter().all(|tag| matches!(tag, None | Some("unknown"))) {
        VideoColor::Legacy
    } else {
        // Partial, contradictory or unsupported declarations are not evidence
        // that either supported conversion describes these samples.
        return None;
    };
    Some(VideoProbe {
        duration: duration_from_probe(true, fields.format.duration.as_bytes())?,
        color,
    })
}

fn duration_from_probe(success: bool, bytes: &[u8]) -> Option<u64> {
    if !success || bytes.len() > 64 {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?.trim();
    let seconds = text.parse::<f64>().ok()?;
    if !seconds.is_finite() || seconds <= 0.0 {
        return None;
    }
    // Parse decimal seconds in integers first so f64 precision does not round MAX_MEDIA_MILLIS.
    if let Some(millis) = decimal_millis(text) {
        return (1..=MAX_MEDIA_MILLIS).contains(&millis).then_some(millis);
    }
    let millis = (seconds * 1000.0).round();
    // This ceiling rounds upward as f64. Compare against the exclusive upper
    // bound before casting, so rounding cannot admit an unrepresentable time.
    if millis < 1.0 || millis >= (MAX_MEDIA_MILLIS + 1) as f64 {
        return None;
    }
    Some(millis as u64)
}

fn decimal_millis(text: &str) -> Option<u64> {
    let text = text.strip_prefix('+').unwrap_or(text);
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    if !whole.bytes().all(|byte| byte.is_ascii_digit())
        || !fraction.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    let whole = if whole.is_empty() {
        0
    } else {
        whole.parse::<u64>().ok()?
    };
    let mut fractional = 0_u64;
    for position in 0..3 {
        fractional = fractional * 10
            + u64::from(fraction.as_bytes().get(position).copied().unwrap_or(b'0') - b'0');
    }
    whole
        .checked_mul(1000)?
        .checked_add(fractional)?
        .checked_add(u64::from(
            fraction.as_bytes().get(3).is_some_and(|byte| *byte >= b'5'),
        ))
}

fn tail_target(video: u64, consent: u64) -> Option<u64> {
    let owed = consent.saturating_sub(video);
    let added = owed.min(MAX_ADDED_TAIL_MILLIS);
    let target = video
        .checked_add(added)
        .filter(|target| *target <= MAX_MEDIA_MILLIS)?;
    (owed <= MAX_ADDED_TAIL_MILLIS).then_some(target)
}

fn save(arguments: &[OsString]) -> Result<()> {
    let [input, destination, filename] = arguments else {
        bail!("save requires exactly three arguments");
    };
    let input = validated_draft_path(input, true)?;
    let destination = validated_video_directory(&input, destination)?;
    validate_filename(filename)?;
    let input_metadata = read_sidecar(&input)?;
    let mut source = open_regular_nofollow(&input)?;
    validate_draft_inode(&input_metadata, &source)?;
    publish_recording(&mut source, &destination, filename)?;
    // Once a complete destination exists, the draft is no longer the only
    // copy. Failure to clean it is harmless and deliberately cannot turn a
    // successful save into a claim that no saved file exists.
    let _ = remove_completed_draft(&input);
    Ok(())
}

fn bounded_number(argument: &OsStr, minimum: u64, maximum: u64, label: &str) -> Result<u64> {
    let text = argument
        .to_str()
        .with_context(|| format!("{label} is not ASCII"))?;
    let value = text
        .parse::<u64>()
        .with_context(|| format!("{label} is not a number"))?;
    if !(minimum..=maximum).contains(&value) {
        bail!("{label} is outside its supported range");
    }
    Ok(value)
}

fn validate_source_name(source: &OsStr) -> Result<()> {
    if source.as_bytes().len() > MAX_DEVICE_NAME_BYTES {
        bail!("sound source identifier is too long");
    }
    if source.as_bytes().contains(&0) {
        bail!("sound source identifier contains a NUL byte");
    }
    Ok(())
}

fn session_home() -> Result<PathBuf> {
    let home = env::var_os("HOME").context("HOME is unavailable")?;
    let home = PathBuf::from(home);
    if !home.is_absolute() {
        bail!("HOME is not absolute");
    }
    Ok(home)
}

fn draft_directory() -> Result<PathBuf> {
    let mut path = session_home()?;
    for component in DRAFT_DIRECTORY {
        path.push(component);
    }
    Ok(path)
}

fn validated_draft_path(path: &OsStr, must_exist: bool) -> Result<PathBuf> {
    let path = PathBuf::from(path);
    let directory = draft_directory()?;
    if path.parent() != Some(directory.as_path()) {
        bail!("draft is outside the private recording directory");
    }
    let name = path
        .file_name()
        .context("draft has no filename")?
        .as_bytes();
    if name.is_empty()
        || name.len() > MAX_FILENAME_BYTES
        || !name.starts_with(b".draft-")
        || !name.ends_with(b".mp4")
        || name.contains(&b'/')
    {
        bail!("draft filename is invalid");
    }
    prepare_private_draft_directory(&directory)?;
    if must_exist {
        let metadata = fs::symlink_metadata(&path).context("read draft metadata")?;
        if !metadata.file_type().is_file() {
            bail!("draft is not a regular file");
        }
    }
    Ok(path)
}

fn prepare_private_draft_directory(directory: &Path) -> Result<()> {
    let home = session_home()?;
    let mut current = home.clone();
    for component in DRAFT_DIRECTORY {
        current.push(component);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_dir() => {}
            Ok(_) => bail!("recording draft path contains a non-directory component"),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                match DirBuilder::new().mode(0o700).create(&current) {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(error) => {
                        return Err(error).context("create private recording directory component");
                    }
                }
                if !fs::symlink_metadata(&current)
                    .context("verify new recording directory component")?
                    .file_type()
                    .is_dir()
                {
                    bail!("recording draft path was replaced while it was created");
                }
            }
            Err(error) => return Err(error).context("read recording directory component"),
        }
    }
    if current != directory {
        bail!("recording draft directory does not match the closed session location");
    }
    let canonical_home = home.canonicalize().context("resolve HOME")?;
    let canonical_directory = directory
        .canonicalize()
        .context("resolve the recording draft directory")?;
    if !canonical_directory.starts_with(canonical_home) {
        bail!("recording draft directory resolves outside HOME");
    }
    // Only after the static no-symlink and canonical-boundary checks is it
    // safe to change permissions on the resolved directory.
    fs::set_permissions(directory, fs::Permissions::from_mode(0o700))
        .context("protect the recording draft directory")?;
    Ok(())
}

fn validated_video_directory(
    draft: &Path,
    path: &OsStr,
) -> Result<seeddesk::recording_store::VideoDestination> {
    validated_video_directory_in(&session_home()?, draft, path)
}

fn validated_video_directory_in(
    home: &Path,
    draft: &Path,
    path: &OsStr,
) -> Result<seeddesk::recording_store::VideoDestination> {
    let destination = seeddesk::recording_store::video_destination_for_draft(home, draft)?;
    if Path::new(path) != destination.path {
        bail!("recording destination differs from the library admitted for this draft");
    }
    destination.open()?;
    Ok(destination)
}

/// Publishes the completed draft via direct link on the same filesystem or via a held staging copy
/// across mount/FS boundaries using the same exclusive-link rule; the draft stays owner-only until
/// published.
fn publish_recording(
    source: &mut File,
    destination: &seeddesk::recording_store::VideoDestination,
    filename: &OsStr,
) -> Result<()> {
    let mode = seeddesk_core::file_mode::ordinary().context("read the file-creation mask")?;
    publish_recording_with_link(source, destination, filename, mode, link_file_exclusive)
}

fn publish_recording_with_link(
    source: &mut File,
    destination: &seeddesk::recording_store::VideoDestination,
    filename: &OsStr,
    mode: u32,
    link_draft: impl FnOnce(&File, &File, &CString) -> Result<()>,
) -> Result<()> {
    validate_filename(filename)?;
    let directory = destination.open()?;
    let target_name = CString::new(filename.as_bytes())?;
    let source_metadata = source.metadata()?;
    if !source_metadata.is_file() {
        bail!("the recording draft is not a regular file");
    }
    if source_metadata.dev() == directory.metadata()?.dev() {
        // The draft's other names are all in owner-only directories.
        source
            .set_permissions(fs::Permissions::from_mode(mode))
            .context("give the saved recording its permissions")?;
        source
            .sync_all()
            .context("make the saved recording durable")?;
        destination.open()?;
        match link_draft(source, &directory, &target_name) {
            Ok(()) => {
                verify_published_recording(destination, filename, source)?;
                directory
                    .sync_all()
                    .context("make the saved filename durable")?;
                return Ok(());
            }
            // Same st_dev can still fail linkat with EXDEV across bind mounts.
            Err(error)
                if error
                    .downcast_ref::<io::Error>()
                    .is_some_and(|error| error.raw_os_error() == Some(libc::EXDEV)) => {}
            Err(error) => return Err(error),
        }
    }
    publish_recording_across_filesystems(
        source,
        destination,
        filename,
        mode,
        &directory,
        &target_name,
    )
}

fn publish_recording_across_filesystems(
    source: &mut File,
    destination: &seeddesk::recording_store::VideoDestination,
    filename: &OsStr,
    mode: u32,
    directory: &File,
    target_name: &CString,
) -> Result<()> {
    let staging_name = OsString::from(format!(".seeddesk-save-{}.partial", uuid::Uuid::new_v4()));
    let (staging_directory, staging_name, mut staging_file) =
        create_exclusive_in(&destination.path, &staging_name)?;
    // The staging file must belong to the exact directory already admitted,
    // including if the path was replaced between the two descriptor opens.
    let staged_metadata = staging_directory.metadata()?;
    let admitted_metadata = directory.metadata()?;
    let copied = (|| -> Result<()> {
        if staged_metadata.dev() != admitted_metadata.dev()
            || staged_metadata.ino() != admitted_metadata.ino()
        {
            bail!("the recording destination was replaced while saving");
        }
        source.seek(SeekFrom::Start(0))?;
        io::copy(source, &mut staging_file).context("copy the recording across filesystems")?;
        staging_file
            .set_permissions(fs::Permissions::from_mode(mode))
            .context("give the saved recording its permissions")?;
        staging_file
            .sync_all()
            .context("make the saved recording durable")?;
        destination.open()?;
        link_file_exclusive(&staging_file, directory, target_name)?;
        verify_published_recording(destination, filename, &staging_file)?;
        directory
            .sync_all()
            .context("make the saved filename durable")?;
        Ok(())
    })();
    // Never remove a visible target on failure: it may already be complete,
    // or another same-user process may have replaced it. The draft is kept.
    drop(staging_file);
    let _ = unlink_at(&staging_directory, &staging_name);
    copied
}

fn verify_published_recording(
    destination: &seeddesk::recording_store::VideoDestination,
    filename: &OsStr,
    file: &File,
) -> Result<()> {
    destination.open()?;
    verify_named_regular_file(&destination.path.join(filename), &file.metadata()?)
        .context("verify the saved recording")
}

fn validate_filename(name: &OsStr) -> Result<()> {
    let bytes = name.as_bytes();
    let text = name.to_str().context("recording filename is not text")?;
    if bytes.is_empty()
        || bytes.len() > MAX_FILENAME_BYTES
        || bytes == b"."
        || bytes == b".."
        || bytes.contains(&b'/')
        || bytes.contains(&0)
        || text.chars().any(char::is_control)
        || !bytes.ends_with(b".mp4")
    {
        bail!("recording filename is invalid");
    }
    Ok(())
}

fn open_directory_nofollow(path: &Path) -> Result<File> {
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)
        .context("open output directory without following a link")?;
    verify_named_directory(path, &directory)?;
    Ok(directory)
}

fn verify_named_directory(path: &Path, directory: &File) -> Result<()> {
    let named = fs::symlink_metadata(path).context("verify output directory")?;
    let opened = directory.metadata()?;
    if !named.file_type().is_dir() || named.dev() != opened.dev() || named.ino() != opened.ino() {
        bail!("output directory was replaced while in use");
    }
    Ok(())
}

fn create_exclusive_in(parent: &Path, name: &OsStr) -> Result<(File, CString, File)> {
    let directory = open_directory_nofollow(parent)?;
    let name = CString::new(name.as_bytes()).context("output filename contains a NUL byte")?;
    // SAFETY: the directory descriptor and NUL-terminated leaf are live for
    // the call. O_EXCL prevents replacement and O_NOFOLLOW refuses a link.
    let descriptor = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDWR | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600,
        )
    };
    if descriptor < 0 {
        return Err(io::Error::last_os_error())
            .context("create output without replacing an existing file");
    }
    // SAFETY: `openat` returned a fresh owned descriptor.
    let file = unsafe { File::from_raw_fd(descriptor) };
    if let Err(error) = verify_named_directory(parent, &directory) {
        drop(file);
        let _ = unlink_at(&directory, &name);
        return Err(error);
    }
    Ok((directory, name, file))
}

fn create_exclusive_draft(path: &Path) -> Result<File> {
    let parent = path.parent().context("draft has no directory")?;
    let name = path.file_name().context("draft has no filename")?;
    let (_directory, _name, file) = create_exclusive_in(parent, name)?;
    Ok(file)
}

/// Link via /proc/self/fd to publish the exact synced inode without a staging-filename race.
fn link_file_exclusive(file: &File, directory: &File, name: &CString) -> Result<()> {
    // descriptor-path: in-process this process links its own descriptor's
    // inode with linkat.
    let descriptor_path = CString::new(format!("/proc/self/fd/{}", file.as_raw_fd()))
        .expect("a decimal descriptor path contains no NUL byte");
    // SAFETY: both C strings and descriptors remain live for this call.
    // `AT_SYMLINK_FOLLOW` follows only the kernel-provided proc descriptor
    // link, while link creation itself fails with EEXIST at the destination.
    let linked = unsafe {
        libc::linkat(
            libc::AT_FDCWD,
            descriptor_path.as_ptr(),
            directory.as_raw_fd(),
            name.as_ptr(),
            libc::AT_SYMLINK_FOLLOW,
        )
    };
    if linked != 0 {
        return Err(io::Error::last_os_error())
            .context("publish recording without replacing an existing file");
    }
    Ok(())
}

fn unlink_at(directory: &File, name: &CString) -> Result<()> {
    // SAFETY: the directory and NUL-terminated leaf are live for the call;
    // flags zero removes only a non-directory entry and never follows it.
    let removed = unsafe { libc::unlinkat(directory.as_raw_fd(), name.as_ptr(), 0) };
    if removed != 0 {
        return Err(io::Error::last_os_error()).context("remove private output");
    }
    Ok(())
}

fn open_regular_nofollow(path: &Path) -> Result<File> {
    let parent = path.parent().context("draft has no directory")?;
    let directory = open_directory_nofollow(parent)?;
    let name = CString::new(
        path.file_name()
            .context("draft has no filename")?
            .as_bytes(),
    )
    .context("draft filename contains a NUL byte")?;
    // SAFETY: the held directory and NUL-terminated leaf are valid for the
    // call. The opened descriptor is independent of later path replacement.
    let descriptor = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if descriptor < 0 {
        return Err(io::Error::last_os_error()).context("open draft without following a link");
    }
    // SAFETY: `openat` returned a fresh owned descriptor.
    let file = unsafe { File::from_raw_fd(descriptor) };
    let opened = file.metadata()?;
    if !opened.file_type().is_file() {
        bail!("draft is not a regular file");
    }
    verify_named_directory(parent, &directory)?;
    let named = fs::symlink_metadata(path).context("verify draft after opening")?;
    if !named.file_type().is_file() || named.dev() != opened.dev() || named.ino() != opened.ino() {
        bail!("draft was replaced while it was opened");
    }
    Ok(file)
}

fn verify_named_regular_file(path: &Path, opened: &fs::Metadata) -> Result<()> {
    let named = fs::symlink_metadata(path).context("verify named recording file")?;
    if !named.file_type().is_file() || named.dev() != opened.dev() || named.ino() != opened.ino() {
        bail!("recording file was replaced while it was in use");
    }
    Ok(())
}

fn remove_regular_draft(path: &Path) -> Result<()> {
    let opened = open_regular_nofollow(path)?;
    let metadata = opened.metadata()?;
    remove_regular_draft_matching(path, metadata.dev(), metadata.ino())
}

fn remove_opened_regular_draft(path: &Path, opened: &File) -> Result<()> {
    let metadata = opened.metadata()?;
    remove_regular_draft_matching(path, metadata.dev(), metadata.ino())
}

fn remove_regular_draft_matching(path: &Path, device: u64, inode: u64) -> Result<()> {
    let opened = open_regular_nofollow(path)?;
    let parent = path.parent().context("draft has no directory")?;
    let directory = open_directory_nofollow(parent)?;
    let name = CString::new(
        path.file_name()
            .context("draft has no filename")?
            .as_bytes(),
    )?;
    let before = opened.metadata()?;
    if before.dev() != device || before.ino() != inode {
        bail!("recording draft was replaced before removal");
    }
    let named = fs::symlink_metadata(path).context("verify draft before removal")?;
    if named.dev() != before.dev() || named.ino() != before.ino() {
        bail!("draft was replaced before removal");
    }
    unlink_at(&directory, &name).context("remove recording draft")
}

use seeddesk::recording_store::Metadata as DraftMetadata;

fn sidecar_path(draft: &Path) -> PathBuf {
    draft.with_extension("json")
}

fn write_sidecar(draft: &Path, metadata: &DraftMetadata) -> Result<()> {
    #[cfg(all(test, feature = "harness-clock"))]
    native_tests::fail_at(native_tests::FinishFault::Sidecar)?;
    let sidecar = sidecar_path(draft);
    let mut file = create_exclusive_draft(&sidecar)?;
    let bytes = serde_json::to_vec(metadata).context("encode recording recovery metadata")?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_SIDECAR_BYTES {
        let _ = remove_opened_regular_draft(&sidecar, &file);
        bail!("recording recovery metadata is too large");
    }
    let written = file.write_all(&bytes).and_then(|()| file.sync_all());
    if let Err(error) = written {
        let _ = remove_opened_regular_draft(&sidecar, &file);
        return Err(error).context("write recording recovery metadata");
    }
    Ok(())
}

fn read_sidecar(draft: &Path) -> Result<DraftMetadata> {
    let sidecar = sidecar_path(draft);
    let file = open_regular_nofollow(&sidecar)?;
    if file.metadata()?.len() > MAX_SIDECAR_BYTES {
        bail!("recording recovery metadata is too large");
    }
    let mut bytes = Vec::new();
    file.take(MAX_SIDECAR_BYTES + 1).read_to_end(&mut bytes)?;
    let metadata: DraftMetadata =
        serde_json::from_slice(&bytes).context("decode recording recovery metadata")?;
    validate_draft_metadata(&metadata)?;
    Ok(metadata)
}

fn validate_draft_metadata(metadata: &DraftMetadata) -> Result<()> {
    if metadata.version != SIDECAR_VERSION
        || !(2..=16_384).contains(&metadata.width)
        || !(2..=16_384).contains(&metadata.height)
        || !(1..=60).contains(&metadata.frames_per_second)
        || !(1..=MAX_MEDIA_MILLIS).contains(&metadata.duration_millis)
        || !matches!(metadata.quality.as_str(), "smaller" | "balanced" | "high")
    {
        bail!("recording recovery metadata is invalid");
    }
    Ok(())
}

fn validate_draft_inode(metadata: &DraftMetadata, draft: &File) -> Result<()> {
    let opened = draft.metadata().context("read recording draft inode")?;
    if !opened.file_type().is_file()
        || opened.dev() != metadata.device
        || opened.ino() != metadata.inode
    {
        bail!("recording draft no longer matches its recovery metadata");
    }
    Ok(())
}

fn remove_completed_draft(draft: &Path) -> Result<()> {
    let metadata = read_sidecar(draft)?;
    let opened = open_regular_nofollow(draft)?;
    validate_draft_inode(&metadata, &opened)?;
    remove_regular_draft_matching(draft, metadata.device, metadata.inode)?;
    // Once the exact media inode is gone, sidecar/receipt cleanup is best-effort: ignoring
    // stale-leaf errors avoids falsely reporting Discard failed when the draft no longer exists.
    let _ = remove_sidecar(draft);
    let _ = remove_regular_draft(&seeddesk::recording_store::video_destination_receipt(draft));
    Ok(())
}

fn remove_sidecar(draft: &Path) -> Result<()> {
    let sidecar = sidecar_path(draft);
    match fs::symlink_metadata(&sidecar) {
        Ok(metadata) if metadata.file_type().is_file() => {
            remove_regular_draft(&sidecar).context("remove recording recovery metadata")
        }
        Ok(_) => bail!("refuse to remove non-regular recovery metadata"),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).context("read recording recovery metadata"),
    }
}

fn format_seconds(millis: u64) -> String {
    format!("{}.{:03}", millis / 1000, millis % 1000)
}

fn publish_finish_status(status: CaptureFinishStatus) {
    let mut output = io::stdout().lock();
    if let Ok(bytes) = serde_json::to_vec(&status) {
        let _ = output.write_all(&bytes);
        let _ = output.write_all(b"\n");
        let _ = output.flush();
    }
}
fn finishing_progress() {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    publish_finish_status(CaptureFinishStatus::Progress {
        sequence: SEQUENCE.fetch_add(1, Ordering::AcqRel).saturating_add(1),
    });
}
const FINISHING_OBSERVATION: seeddesk::clock::Watchdog =
    seeddesk::clock::Watchdog::named("recorder.finishing_observation");
struct FinishingProgress {
    stop: Arc<seeddesk_wait::Flag>,
    thread: Option<thread::JoinHandle<()>>,
}
impl FinishingProgress {
    fn new(pid: u32) -> Result<Self> {
        Self::observe(format!("/proc/{pid}/io"))
    }
    fn main_thread() -> Result<Self> {
        let pid = std::process::id();
        Self::observe(format!("/proc/{pid}/task/{pid}/io"))
    }
    fn observe(io_path: String) -> Result<Self> {
        use std::os::fd::AsFd;
        let stop = Arc::new(seeddesk_wait::Flag::new()?);
        let cancelled = stop.clone();
        let worker = thread::Builder::new()
            .name("recording-progress".into())
            .spawn(move || {
                let mut previous = 0;
                loop {
                    let io = fs::read_to_string(&io_path).ok().map(|text| {
                        text.lines()
                            .filter_map(|line| {
                                let (key, value) = line.split_once(": ")?;
                                matches!(key, "rchar" | "wchar")
                                    .then(|| value.parse::<u64>().ok())
                                    .flatten()
                            })
                            .fold(0u64, u64::saturating_add)
                    });
                    if let Some(bytes) = io {
                        if bytes > previous {
                            previous = bytes;
                            finishing_progress();
                        }
                    }
                    if cancelled.is_raised() {
                        break;
                    }
                    let _ = seeddesk_wait::ready(
                        cancelled.as_fd(),
                        seeddesk_wait::Interest::Readable,
                        &FINISHING_OBSERVATION.within(Duration::from_secs(1)),
                    );
                }
            })?;
        Ok(Self {
            stop,
            thread: Some(worker),
        })
    }
}
impl Drop for FinishingProgress {
    fn drop(&mut self) {
        self.stop.raise();
        if let Some(worker) = self.thread.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filename_validation_rejects_traversal_and_non_mp4_names() {
        for invalid in [
            "",
            ".",
            "..",
            "../escape.mp4",
            "a/b.mp4",
            "line\nbreak.mp4",
            "movie",
        ] {
            assert!(
                validate_filename(OsStr::new(invalid)).is_err(),
                "{invalid:?}"
            );
        }
        assert!(validate_filename(OsStr::from_bytes(b"invalid-\xff.mp4")).is_err());
        assert!(validate_filename(OsStr::new("A recording (trimmed).mp4")).is_ok());
    }

    #[test]
    fn source_names_are_opaque_and_bounded() {
        assert!(validate_source_name(OsStr::new("")).is_ok());
        assert!(validate_source_name(OsStr::from_bytes(&[0xff, b'a'])).is_ok());
        assert!(validate_source_name(OsStr::from_bytes(&vec![b'a'; 513])).is_err());
    }

    #[test]
    fn media_time_has_exact_millisecond_spelling() {
        assert_eq!(format_seconds(0), "0.000");
        assert_eq!(format_seconds(12_345), "12.345");
    }

    #[test]
    fn probe_duration_keeps_long_media_and_checks_float_rounding_before_casting() {
        for (seconds, expected) in [
            ("86400", Some(86_400_000)),
            ("86400.001", Some(86_400_001)),
            ("86401", Some(86_401_000)),
            ("0.0005", Some(1)),
            ("0.0001", None),
            ("0", None),
            ("-1", None),
            ("NaN", None),
            ("inf", None),
            ("9223372036854.774", Some(9_223_372_036_854_774)),
            ("9223372036854.775", Some(MAX_MEDIA_MILLIS)),
            ("9223372036854.7754", Some(MAX_MEDIA_MILLIS)),
            ("9223372036854.7755", None),
            ("9223372036854.776", None),
            ("1e100", None),
        ] {
            assert_eq!(
                duration_from_probe(true, seconds.as_bytes()),
                expected,
                "{seconds}"
            );
        }
        assert_eq!(duration_from_probe(false, b"86401"), None);
        assert_eq!(duration_from_probe(true, &[b'1'; 65]), None);
        assert_eq!(duration_from_probe(true, &[0xff]), None);
    }

    #[test]
    fn bt709_conversion_tags_its_frames_with_the_streams_declared_color() {
        let (conversion, tagging) = BT709_RGB_TO_YUV.rsplit_once(',').unwrap();
        assert!(conversion.ends_with("format=yuv420p"));
        let options = tagging
            .strip_prefix("setparams=")
            .expect("frames are tagged after the conversion")
            .split(':')
            .map(|option| option.split_once('=').unwrap())
            .collect::<std::collections::BTreeMap<_, _>>();
        let declared = VIDEO_COLOR_ARGUMENTS
            .as_chunks::<2>()
            .0
            .iter()
            .map(|[option, value]| {
                let name = match *option {
                    "-color_primaries" => "color_primaries",
                    "-color_trc" => "color_trc",
                    "-colorspace" => "colorspace",
                    "-color_range" => "range",
                    other => panic!("undeclared stream color option {other}"),
                };
                (name, *value)
            })
            .collect::<std::collections::BTreeMap<_, _>>();
        assert_eq!(options, declared);
        assert!(video_filter(30).ends_with(BT709_RGB_TO_YUV));
    }

    #[test]
    fn video_probe_accepts_only_complete_bt709_or_legacy_untagged_metadata() {
        let untagged = serde_json::json!({
            "streams": [{"codec_name":"h264", "pix_fmt":"yuv420p"}],
            "format": {"duration":"1.200"},
        });
        let parse =
            |value: &serde_json::Value| video_from_probe(true, &serde_json::to_vec(value).unwrap());
        assert_eq!(
            parse(&untagged),
            Some(VideoProbe {
                duration: 1200,
                color: VideoColor::Legacy
            })
        );
        let mut tagged = untagged.clone();
        for (key, value) in [
            ("color_primaries", "bt709"),
            ("color_transfer", "bt709"),
            ("color_space", "bt709"),
            ("color_range", "tv"),
        ] {
            tagged["streams"][0][key] = value.into();
        }
        assert_eq!(
            parse(&tagged),
            Some(VideoProbe {
                duration: 1200,
                color: VideoColor::Bt709
            })
        );
        // FFprobe 9 adds empty top-level program and stream-group sections.
        let mut newer = tagged.clone();
        newer["programs"] = serde_json::json!([]);
        newer["stream_groups"] = serde_json::json!([]);
        assert_eq!(parse(&newer), parse(&tagged));
        for key in [
            "color_primaries",
            "color_transfer",
            "color_space",
            "color_range",
        ] {
            for value in ["unknown", "smpte170m", "pc", "iec61966-2-1", ""] {
                let mut invalid = tagged.clone();
                invalid["streams"][0][key] = value.into();
                assert_eq!(parse(&invalid), None, "{key}={value}");
            }
            let mut partial = tagged.clone();
            partial["streams"][0].as_object_mut().unwrap().remove(key);
            assert_eq!(parse(&partial), None);
        }
        let mut unknown = untagged.clone();
        for key in [
            "color_primaries",
            "color_transfer",
            "color_space",
            "color_range",
        ] {
            unknown["streams"][0][key] = "unknown".into();
        }
        assert_eq!(parse(&unknown), parse(&untagged));
        assert_eq!(
            video_from_probe(false, &serde_json::to_vec(&tagged).unwrap()),
            None
        );
        assert_eq!(video_from_probe(true, &[b' '; 1025]), None);
        assert_eq!(video_from_probe(true, br#"{"streams":[{"codec_name":"h264","pix_fmt":"yuv420p","color_range":"tv","color_range":"unknown"}],"format":{"duration":"1"}}"#), None);
    }

    #[test]
    fn a_tail_budget_never_truncates_the_encoded_prefix() {
        assert_eq!(tail_target(86_401_000, 86_402_000), Some(86_402_000));
        assert_eq!(tail_target(86_401_000, 1), Some(86_401_000));
        assert_eq!(
            tail_target(100, 100 + MAX_ADDED_TAIL_MILLIS),
            Some(100 + MAX_ADDED_TAIL_MILLIS)
        );
        assert_eq!(tail_target(100, 101 + MAX_ADDED_TAIL_MILLIS), None);
        assert_eq!(tail_target(MAX_MEDIA_MILLIS, MAX_MEDIA_MILLIS + 1), None);
        assert_eq!(tail_target(u64::MAX, u64::MAX), None);
    }

    #[test]
    fn recovery_metadata_is_strictly_bounded() {
        let valid = DraftMetadata {
            version: SIDECAR_VERSION,
            width: 1920,
            height: 1080,
            frames_per_second: 30,
            duration_millis: 5_000,
            audio_lost: Vec::new(),
            quality: "balanced".to_owned(),
            microphone: true,
            system: false,
            device: 1,
            inode: 2,
        };
        assert!(validate_draft_metadata(&valid).is_ok());
        assert!(validate_draft_metadata(&DraftMetadata {
            duration_millis: 0,
            ..valid.clone()
        })
        .is_err());
        // Older sidecars can describe trimmed drafts whose lineage this recorder can no longer
        // clean up, so reject prior sidecar versions outright rather than claiming half.
        assert!(validate_draft_metadata(&DraftMetadata {
            version: SIDECAR_VERSION - 1,
            ..valid.clone()
        })
        .is_err());
        assert!(validate_draft_metadata(&DraftMetadata {
            quality: "invented".to_owned(),
            ..valid
        })
        .is_err());
    }

    #[test]
    fn a_consent_that_began_before_this_program_ran_is_where_the_recording_starts() {
        let now_micros = 300_000_000_u64;
        let now = seeddesk::clock::behaviour();
        let started = consent_started_instant_at(OsStr::new("297700000"), Some(now_micros), now);
        assert_eq!(
            now.duration_since(started),
            Duration::from_millis(2_300),
            "a delayed launch keeps the exact consent timestamp"
        );
        for (argument, micros) in [
            ("", Some(now_micros)), // the generation could not read its clock
            ("not-a-moment", Some(now_micros)),
            ("300000001", Some(now_micros)), // in the future
            ("1000", Some(now_micros)),      // further back than a launch can take
            ("297700000", None),             // this program cannot read its clock
        ] {
            let started = consent_started_instant_at(OsStr::new(argument), micros, now);
            assert_eq!(
                started, now,
                "{argument:?} with now {micros:?} must start the recording now"
            );
        }
    }

    #[test]
    fn malformed_commands_are_refused_before_starting_a_program() {
        assert!(run(&[]).is_err());
        assert!(run(&[OsString::from("record")]).is_err());
        assert!(run(&[OsString::from("unknown")]).is_err());
        // Editing a recording was the review sheet's, and the sheet is gone.
        // Nothing may launch a helper that removes or rewrites a draft.
        assert!(run(&[OsString::from("trim")]).is_err());
        assert!(run(&[OsString::from("discard")]).is_err());
    }

    /// The broker keeps only a failed recording's exit status, so each stage
    /// has one of its own and keeps it through any context above it.
    #[test]
    fn a_failed_recording_exits_with_the_status_of_the_stage_it_failed_at() {
        let failures = [
            RecordingFailure::FramesUndelivered,
            RecordingFailure::EncoderFailed,
            RecordingFailure::AudioLost,
            RecordingFailure::HeldTailFailed,
            RecordingFailure::MediaJoinFailed,
            RecordingFailure::NoVideo,
            RecordingFailure::RecoveryRecordFailed,
            RecordingFailure::FinishKept,
            RecordingFailure::NoH264Encoder,
            RecordingFailure::VideoFolderUnavailable,
        ];
        let statuses = failures
            .iter()
            .map(|failure| *failure as u8)
            .collect::<Vec<_>>();
        let mut distinct = statuses.clone();
        distinct.sort_unstable();
        distinct.dedup();
        assert_eq!(distinct.len(), failures.len(), "two stages share a status");
        assert!(!statuses.contains(&(RecordingFailure::Operation as u8)));
        for failure in failures {
            let error = Err::<(), _>(classified(failure))
                .context("the media encoder ended before the capture input")
                .context("record")
                .unwrap_err();
            assert_eq!(RecordingFailure::of(&error), failure);
        }
        let unclassified = anyhow::anyhow!("draft filename is invalid").context("record");
        assert_eq!(
            RecordingFailure::of(&unclassified),
            RecordingFailure::Operation
        );
        let recovery = anyhow::anyhow!("write the sidecar")
            .context(ClassifiedFailure(RecordingFailure::RecoveryRecordFailed))
            .context("record");
        assert_eq!(
            RecordingFailure::of(&recovery),
            RecordingFailure::RecoveryRecordFailed
        );
    }

    #[test]
    fn a_failed_copy_drains_its_source() {
        struct Broken;
        impl Write for Broken {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed"))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let bytes = vec![7_u8; MAX_FRAME_BYTES * 3];
        let mut source = bytes.as_slice();
        let mut stream =
            monotonic_video::VideoStream::new(Broken, 128, 128, 30, || std::time::Duration::ZERO)
                .unwrap();
        let copied =
            copy_frames(&mut source, &mut stream).expect("the source itself stays readable");
        assert!(copied.sink_error.is_some());
        assert_eq!(copied.bytes, u64::try_from(bytes.len()).unwrap());
        assert!(source.is_empty(), "the broker-facing input was drained");
    }

    #[test]
    fn small_h264_frames_keep_visible_track_geometry_pixels_and_packet_timestamps() {
        use seeddesk_test_seal::media::Process;
        seeddesk_test_seal::seal_test!();
        fn mp4_box<'a>(mut bytes: &'a [u8], wanted: &[u8; 4]) -> &'a [u8] {
            while bytes.len() >= 8 {
                let length = u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize;
                assert!(length >= 8 && length <= bytes.len());
                if &bytes[4..8] == wanted {
                    return &bytes[8..length];
                }
                bytes = &bytes[length..];
            }
            panic!("missing MP4 box {wanted:?}");
        }
        fn packets(
            path: &Path,
            directory: &Path,
        ) -> Vec<(serde_json::Value, serde_json::Value, serde_json::Value)> {
            let mut command = media_command(FFPROBE);
            command
                .args([
                    "-v",
                    "error",
                    "-show_packets",
                    "-show_data_hash",
                    "sha256",
                    "-of",
                    "json",
                ])
                .arg(path);
            let answer = Process::spawn(&command, directory, None).finish();
            let value: serde_json::Value = serde_json::from_slice(&answer).unwrap();
            value["packets"]
                .as_array()
                .unwrap()
                .iter()
                .map(|packet| {
                    (
                        packet["pts_time"].clone(),
                        packet["duration_time"].clone(),
                        packet["data_hash"].clone(),
                    )
                })
                .collect()
        }
        let directory = tempfile::tempdir().unwrap();
        let host = h264::host();
        assert_eq!(
            H264Encoder::X264.frame_arguments(2, 2, "null"),
            ["-vf", "null"]
        );
        assert_eq!(
            H264Encoder::OpenH264.frame_arguments(20, 22, "null"),
            ["-vf", "null"]
        );
        for (width, height) in [
            (8, 10),
            (20, 8),
            (8, 20),
            (2, 2),
            (17, 9),
            (9, 17),
            (20, 22),
        ] {
            let visible_size = (width / 2 * 2, height / 2 * 2);
            let mut input = Vec::new();
            let mut moments = [0, 300, 1_000].into_iter();
            {
                let mut stream =
                    monotonic_video::VideoStream::new(&mut input, width, height, 10, || {
                        Duration::from_millis(moments.next().unwrap())
                    })
                    .unwrap();
                for color in [[240, 32, 32, 255], [32, 240, 32, 255], [32, 32, 240, 255]] {
                    stream
                        .write_all(&color.repeat((width * height) as usize))
                        .unwrap();
                }
            }
            let mut video = CaptureScratch(
                seeddesk::recording_store::Scratch::new_in(directory.path(), "coded.mp4").unwrap(),
            );
            // Exercise the OpenH264 geometry on every host. Fedora uses its
            // actual OpenH264 here; other hosts prove the same H.264 crop and
            // MP4 remux using their installed encoder.
            let input_path = directory.path().join("source.mkv");
            seeddesk_atomic_file::write(&input_path, &input).unwrap();
            let mut command = video_encoder_command();
            command
                .args(H264Encoder::OpenH264.frame_arguments(width, height, &video_filter(10)))
                .args(host.arguments(18, "ultrafast"))
                .args(["-pix_fmt", "yuv420p", "-y"])
                .arg(&video.path);
            Process::spawn(
                &command,
                directory.path(),
                Some(File::open(&input_path).unwrap().into()),
            )
            .finish();
            let original_packets = packets(&video.path, directory.path());
            let visible = remux_visible_video(&mut video, width, height).unwrap();
            assert_eq!(packets(&visible.path, directory.path()), original_packets);
            assert_eq!(visible.path, video.path);
            assert_eq!(
                fs::read_dir(visible.room())
                    .unwrap()
                    .filter_map(Result::ok)
                    .filter(|entry| entry
                        .path()
                        .extension()
                        .is_some_and(|extension| extension == "mp4"))
                    .count(),
                1,
            );
            let movie = fs::read(&visible.path).unwrap();
            let track = mp4_box(mp4_box(mp4_box(&movie, b"moov"), b"trak"), b"tkhd");
            let dimension =
                |offset| u32::from_be_bytes(track[offset..offset + 4].try_into().unwrap()) >> 16;
            assert_eq!(
                (
                    u64::from(dimension(track.len() - 8)),
                    u64::from(dimension(track.len() - 4))
                ),
                visible_size
            );
            let descriptions = mp4_box(
                mp4_box(
                    mp4_box(mp4_box(mp4_box(&movie, b"moov"), b"trak"), b"mdia"),
                    b"minf",
                ),
                b"stbl",
            );
            let descriptions = mp4_box(descriptions, b"stsd");
            let avc = mp4_box(&descriptions[8..], b"avc1");
            assert_eq!(
                (
                    u64::from(u16::from_be_bytes(avc[24..26].try_into().unwrap())),
                    u64::from(u16::from_be_bytes(avc[26..28].try_into().unwrap()))
                ),
                visible_size,
            );
            let mut command = media_command(FFMPEG);
            command
                .args(["-nostdin", "-v", "error", "-i"])
                .arg(&visible.path)
                .args(["-f", "rawvideo", "-pix_fmt", "rgba", "pipe:1"]);
            let decoded = Process::spawn(&command, directory.path(), None).finish();
            let frame_bytes = (visible_size.0 * visible_size.1 * 4) as usize;
            assert_eq!(decoded.len(), 11 * frame_bytes);
            for (frame, channel) in [(0, 0), (3, 1), (10, 2)] {
                let pixel = &decoded[frame * frame_bytes..frame * frame_bytes + 4];
                assert!(pixel[channel] > 128, "visible pixel: {pixel:?}");
                assert!(pixel[(channel + 1) % 3] < 96, "visible pixel: {pixel:?}");
            }
        }
    }

    #[test]
    fn visible_movie_declarations_reject_unexpected_geometry_before_writing() {
        seeddesk_test_seal::seal_test!();
        fn atom(kind: &[u8; 4], contents: &[u8]) -> Vec<u8> {
            [
                u32::try_from(contents.len() + 8)
                    .unwrap()
                    .to_be_bytes()
                    .as_slice(),
                kind.as_slice(),
                contents,
            ]
            .concat()
        }
        for version in [0, 1] {
            let mut track = vec![0; if version == 0 { 84 } else { 96 }];
            track[0] = version;
            let end = track.len();
            track[end - 8..end - 4].copy_from_slice(&(16_u32 << 16).to_be_bytes());
            track[end - 4..].copy_from_slice(&(16_u32 << 16).to_be_bytes());
            let mut avc = vec![0; 78];
            avc[24..26].copy_from_slice(&16_u16.to_be_bytes());
            avc[26..28].copy_from_slice(&12_u16.to_be_bytes());
            let descriptions = [&[0, 0, 0, 0, 0, 0, 0, 1][..], &atom(b"avc1", &avc)].concat();
            let media = atom(
                b"mdia",
                &atom(b"minf", &atom(b"stbl", &atom(b"stsd", &descriptions))),
            );
            let movie = atom(
                b"moov",
                &atom(b"trak", &[atom(b"tkhd", &track), media].concat()),
            );
            let mut file = tempfile::tempfile().unwrap();
            file.write_all(&movie).unwrap();
            assert!(declare_visible_dimensions(&mut file, 8, 10).is_err());
            file.rewind().unwrap();
            let mut unchanged = Vec::new();
            file.read_to_end(&mut unchanged).unwrap();
            assert_eq!(
                unchanged, movie,
                "a refused description must leave the track untouched"
            );
        }
    }

    #[test]
    fn monotonic_video_preserves_timestamps_pixels_and_encoder_duration_across_civil_jumps() {
        use std::time::Duration;
        struct ShortWrites(Vec<u8>);
        impl Write for ShortWrites {
            fn write(&mut self, input: &[u8]) -> io::Result<usize> {
                let count = input.len().min(7);
                self.0.extend_from_slice(&input[..count]);
                Ok(count)
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let directory = tempfile::tempdir().unwrap();
        let pixels: Vec<u8> = [[255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255]]
            .into_iter()
            .flat_map(|pixel| pixel.repeat(64))
            .collect();
        let mut elapsed = [0, 300, 1_000].into_iter();
        let mut sink = ShortWrites(Vec::new());
        {
            let mut stream = monotonic_video::VideoStream::new(&mut sink, 8, 8, 10, || {
                Duration::from_millis(elapsed.next().expect("one timestamp per frame"))
            })
            .unwrap();
            for part in pixels.chunks(13) {
                stream.write_all(part).unwrap();
            }
        }
        assert!(elapsed.next().is_none());
        let input = directory.path().join("frames.mkv");
        seeddesk_atomic_file::write(&input, &sink.0).unwrap();
        let probe = media_command(FFPROBE)
            .args(["-v", "error", "-show_packets", "-of", "json"])
            .arg(&input)
            .output()
            .unwrap();
        assert!(
            probe.status.success(),
            "{}",
            String::from_utf8_lossy(&probe.stderr)
        );
        let packets: serde_json::Value = serde_json::from_slice(&probe.stdout).unwrap();
        let timestamps: Vec<_> = packets["packets"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["pts"].as_u64().unwrap())
            .collect();
        assert_eq!(timestamps, [0, 300, 1_000]);
        let decoded = media_command(FFMPEG)
            .args(["-nostdin", "-v", "error", "-i"])
            .arg(&input)
            .args([
                "-fps_mode",
                "passthrough",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "rgba",
                "pipe:1",
            ])
            .output()
            .unwrap();
        assert!(
            decoded.status.success(),
            "{}",
            String::from_utf8_lossy(&decoded.stderr)
        );
        assert_eq!(decoded.stdout, pixels);

        // Only this encoder process sees a jumping civil clock. The host and
        // guest clocks remain untouched; FFmpeg's monotonic clock is unchanged.
        let shim = directory.path().join("civil-jumps.so");
        let mut compiler = Command::new("cc")
            .args(["-std=c11", "-shared", "-fPIC", "-x", "c", "-", "-o"])
            .arg(&shim)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        compiler
            .stdin
            .take()
            .unwrap()
            .write_all(
                br#"
#include <stdint.h>
#include <stdatomic.h>
int64_t av_gettime(void) {
    static atomic_uint calls;
    unsigned n = atomic_fetch_add(&calls, 1);
    return INT64_C(1700000000000000) + (n % 2 ? -INT64_C(3000000) : INT64_C(2000000));
}
"#,
            )
            .unwrap();
        assert!(compiler.wait().unwrap().success());
        let output = directory.path().join("encoded.mp4");
        let encoded = video_encoder_command()
            .env("LD_PRELOAD", &shim)
            .env("LC_NUMERIC", "de_DE.UTF-8")
            .args([
                "-c:v",
                h264::host().ffmpeg_name(),
                "-pix_fmt",
                "yuv420p",
                "-y",
            ])
            .args(h264::host().frame_arguments(8, 8, &video_filter(10)))
            .arg(&output)
            .stdin(File::open(&input).unwrap())
            .output()
            .unwrap();
        assert!(
            encoded.status.success(),
            "{}",
            String::from_utf8_lossy(&encoded.stderr)
        );
        assert_eq!(probed_duration(output.to_str().unwrap()), Some(1_100));
    }

    #[test]
    fn background_command_uses_direct_arguments() {
        let suspicious = OsString::from("device;touch /tmp/not-a-command");
        assert!(validate_source_name(&suspicious).is_ok());
        let scratch = tempfile::tempfile().unwrap();
        let command = native_audio::command(&suspicious, OsStr::new("1234"), &scratch).unwrap();
        // The reader is told the scratch's slot, which its launch hands the
        // scratch over at, never this process's number for it.
        let slot = SlotRange::RECORDING_FILES.slot(0).unwrap();
        assert_eq!(command.inherited_slots().collect::<Vec<_>>(), [slot]);
        #[cfg(feature = "harness-clock")]
        {
            let environment = command.rendered_environment();
            let value = environment
                .iter()
                .find(|(key, _)| *key == seeddesk_test_seal::media::CHILD)
                .unwrap()
                .1
                .to_str()
                .unwrap();
            let invocation: seeddesk_test_seal::media::Invocation =
                serde_json::from_str(value).unwrap();
            assert_eq!(invocation.arguments[1], suspicious);
            assert_eq!(invocation.arguments[2], "1234");
            assert_eq!(invocation.arguments[3], slot.number().to_string().as_str());
        }
        #[cfg(not(feature = "harness-clock"))]
        {
            let arguments = command.rendered_arguments();
            assert_eq!(arguments[0], "audio");
            assert_eq!(arguments[1], suspicious);
            assert_eq!(arguments[2], "1234");
            assert_eq!(arguments[3], slot.number().to_string().as_str());
        }
        assert!(matches!(
            command.program(),
            Program::Path(program) if *program == env::current_exe().unwrap()
        ));
    }

    fn destination_at(path: &Path) -> seeddesk::recording_store::VideoDestination {
        let metadata = fs::symlink_metadata(path).unwrap();
        seeddesk::recording_store::VideoDestination {
            path: path.to_owned(),
            device: metadata.dev(),
            inode: metadata.ino(),
        }
    }

    #[test]
    fn saver_accepts_only_the_library_admitted_for_this_draft() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path();
        let private = seeddesk::recording_store::directory(home);
        fs::create_dir_all(&private).unwrap();
        let library = home.join("Films");
        fs::create_dir(&library).unwrap();
        let destination = destination_at(&library);
        let draft = private.join(".draft-library.mp4");
        seeddesk::recording_store::retain_video_destination(home, &draft, &destination).unwrap();
        assert_eq!(
            validated_video_directory_in(home, &draft, library.as_os_str()).unwrap(),
            destination
        );
        assert!(
            validated_video_directory_in(home, &draft, home.join("Videos").as_os_str()).is_err()
        );
        assert!(validated_video_directory_in(home, &draft, home.as_os_str()).is_err());
        fs::rename(&library, home.join("old-library")).unwrap();
        fs::create_dir(&library).unwrap();
        assert!(validated_video_directory_in(home, &draft, library.as_os_str()).is_err());
        let legacy = private.join(".draft-legacy.mp4");
        assert_eq!(
            validated_video_directory_in(home, &legacy, home.join("Videos").as_os_str())
                .unwrap()
                .path,
            home.join("Videos")
        );
        assert!(validated_video_directory_in(home, &legacy, library.as_os_str()).is_err());
    }

    #[test]
    fn recording_publication_links_the_admitted_inode_without_copying() {
        let root = tempfile::tempdir().unwrap();
        let library = root.path().join("Films");
        fs::create_dir(&library).unwrap();
        let destination = destination_at(&library);
        let source_path = root.path().join("draft.mp4");
        let mut source = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&source_path)
            .unwrap();
        source.write_all(b"complete recording").unwrap();
        publish_recording(&mut source, &destination, OsStr::new("recording.mp4")).unwrap();
        let published = fs::symlink_metadata(library.join("recording.mp4")).unwrap();
        let draft = source.metadata().unwrap();
        assert_eq!(
            (published.dev(), published.ino()),
            (draft.dev(), draft.ino())
        );
        assert_eq!(
            fs::read(library.join("recording.mp4")).unwrap(),
            b"complete recording"
        );
        assert_eq!(
            fs::read_dir(&library).unwrap().count(),
            1,
            "same-filesystem publication has no staging copy"
        );
        assert!(
            source_path.exists(),
            "publication leaves draft cleanup to the successful save"
        );
    }

    #[test]
    fn recording_publication_streams_after_a_same_device_exdev_and_keeps_the_draft() {
        let root = tempfile::tempdir().unwrap();
        let library = root.path().join("Films");
        fs::create_dir(&library).unwrap();
        let destination = destination_at(&library);
        let source_path = root.path().join("draft.mp4");
        let mut source = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&source_path)
            .unwrap();
        source.write_all(b"complete recording").unwrap();
        assert_eq!(
            source.metadata().unwrap().dev(),
            destination.open().unwrap().metadata().unwrap().dev()
        );
        let attempted = std::cell::Cell::new(false);
        let link_refused = |_: &File, _: &File, _: &CString| -> Result<()> {
            attempted.set(true);
            Err(io::Error::from_raw_os_error(libc::EXDEV)).context("injected link refusal")
        };
        publish_recording_with_link(
            &mut source,
            &destination,
            OsStr::new("recording.mp4"),
            0o644,
            link_refused,
        )
        .unwrap();
        assert!(
            attempted.get(),
            "equal device numbers attempt the direct link first"
        );
        let published = library.join("recording.mp4");
        assert_eq!(fs::read(&published).unwrap(), b"complete recording");
        assert_ne!(
            fs::metadata(&published).unwrap().ino(),
            source.metadata().unwrap().ino()
        );
        assert_eq!(fs::read(&source_path).unwrap(), b"complete recording");
        assert_eq!(
            fs::read_dir(&library).unwrap().count(),
            1,
            "the completed copy leaves no staging file"
        );
        // EXDEV's streaming route must still refuse a name another save owns.
        assert!(publish_recording_with_link(
            &mut source,
            &destination,
            OsStr::new("recording.mp4"),
            0o644,
            |_, _, _| Err(io::Error::from_raw_os_error(libc::EXDEV))
                .context("injected link refusal")
        )
        .is_err());
        assert_eq!(fs::read(&published).unwrap(), b"complete recording");
        assert_eq!(fs::read(&source_path).unwrap(), b"complete recording");
        assert_eq!(
            fs::read_dir(&library).unwrap().count(),
            1,
            "the refused copy removes its staging file"
        );
    }

    #[test]
    fn recording_publication_preserves_other_link_errors_without_copying() {
        let root = tempfile::tempdir().unwrap();
        let library = root.path().join("Films");
        fs::create_dir(&library).unwrap();
        let destination = destination_at(&library);
        let source_path = root.path().join("draft.mp4");
        let mut source = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&source_path)
            .unwrap();
        source.write_all(b"retained draft").unwrap();
        for refusal in [
            io::Error::from_raw_os_error(libc::EEXIST),
            io::Error::from_raw_os_error(libc::EPERM),
            io::Error::other("EXDEV"),
        ] {
            let expected = refusal.raw_os_error();
            let failure = publish_recording_with_link(
                &mut source,
                &destination,
                OsStr::new("recording.mp4"),
                0o644,
                |_, _, _| Err(refusal).context("injected link refusal"),
            )
            .unwrap_err();
            let actual = failure.downcast_ref::<io::Error>().unwrap();
            assert_eq!(actual.raw_os_error(), expected);
            assert_eq!(
                fs::read_dir(&library).unwrap().count(),
                0,
                "other link failures must not publish a copy"
            );
            assert_eq!(fs::read(&source_path).unwrap(), b"retained draft");
        }
    }

    #[test]
    fn recording_publication_refuses_existing_targets_and_replaced_library() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let library = root.path().join("Films");
        fs::create_dir(&library).unwrap();
        let destination = destination_at(&library);
        let mut source = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(root.path().join("draft.mp4"))
            .unwrap();
        source.write_all(b"recording").unwrap();
        seeddesk_atomic_file::write(library.join("taken.mp4"), b"existing content").unwrap();
        assert!(publish_recording(&mut source, &destination, OsStr::new("taken.mp4")).is_err());
        assert_eq!(
            fs::read(library.join("taken.mp4")).unwrap(),
            b"existing content"
        );
        symlink(root.path().join("elsewhere"), library.join("linked.mp4")).unwrap();
        assert!(publish_recording(&mut source, &destination, OsStr::new("linked.mp4")).is_err());
        fs::rename(&library, root.path().join("old-library")).unwrap();
        fs::create_dir(&library).unwrap();
        assert!(publish_recording(&mut source, &destination, OsStr::new("recording.mp4")).is_err());
        assert_eq!(fs::read_dir(&library).unwrap().count(), 0);
    }

    #[test]
    fn saved_recordings_get_the_mode_an_ordinary_save_gives() {
        let draft = |path: &Path| {
            let mut draft = OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(path)
                .unwrap();
            draft.write_all(b"recording").unwrap();
            draft
        };
        for (umask, expected) in [(0o022, 0o644), (0o077, 0o600)] {
            let root = tempfile::tempdir().unwrap();
            let library = root.path().join("Films");
            fs::create_dir(&library).unwrap();
            let destination = destination_at(&library);
            let directory = destination.open().unwrap();
            let mode = seeddesk_core::file_mode::ordinary_under(umask);
            publish_recording_with_link(
                &mut draft(&root.path().join("linked-draft.mp4")),
                &destination,
                OsStr::new("linked.mp4"),
                mode,
                link_file_exclusive,
            )
            .unwrap();
            publish_recording_across_filesystems(
                &mut draft(&root.path().join("copied-draft.mp4")),
                &destination,
                OsStr::new("copied.mp4"),
                mode,
                &directory,
                &CString::new("copied.mp4").unwrap(),
            )
            .unwrap();
            for saved in ["linked.mp4", "copied.mp4"] {
                assert_eq!(
                    fs::metadata(library.join(saved)).unwrap().mode() & 0o777,
                    expected,
                    "{saved} under umask {umask:03o}"
                );
            }
        }
    }

    #[test]
    fn cross_filesystem_publication_streams_exclusively_and_cleans_failed_staging() {
        let root = tempfile::tempdir().unwrap();
        let library = root.path().join("Films");
        fs::create_dir(&library).unwrap();
        let destination = destination_at(&library);
        let directory = destination.open().unwrap();
        let source_path = root.path().join("draft.mp4");
        let mut source = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&source_path)
            .unwrap();
        source.write_all(b"whole recording").unwrap();
        let name = OsStr::new("recording.mp4");
        let target = CString::new(name.as_bytes()).unwrap();
        // Exercise the actual streaming route without relying on the host's
        // mount layout; production selects it for different devices or EXDEV.
        publish_recording_across_filesystems(
            &mut source,
            &destination,
            name,
            0o644,
            &directory,
            &target,
        )
        .unwrap();
        assert_eq!(fs::read(library.join(name)).unwrap(), b"whole recording");
        assert_ne!(
            fs::symlink_metadata(library.join(name)).unwrap().ino(),
            source.metadata().unwrap().ino()
        );
        assert!(publish_recording_across_filesystems(
            &mut source,
            &destination,
            name,
            0o644,
            &directory,
            &target
        )
        .is_err());
        assert_eq!(fs::read(library.join(name)).unwrap(), b"whole recording");
        let mut unreadable = OpenOptions::new().write(true).open(&source_path).unwrap();
        assert!(publish_recording_across_filesystems(
            &mut unreadable,
            &destination,
            OsStr::new("failed.mp4"),
            0o644,
            &directory,
            &CString::new("failed.mp4").unwrap()
        )
        .is_err());
        assert_eq!(
            fs::read_dir(&library).unwrap().count(),
            1,
            "both refused saves removed their private staging files"
        );
        assert_eq!(fs::read(source_path).unwrap(), b"whole recording");
    }

    #[test]
    fn exclusive_outputs_resist_overwrite_links_and_replacement() {
        use std::os::unix::fs::symlink;

        let directory = tempfile::tempdir().expect("a private output directory");
        let name = OsStr::new("recording.mp4");
        let (_, _, mut first) =
            create_exclusive_in(directory.path(), name).expect("create a fresh output");
        first.write_all(b"complete").unwrap();
        assert!(
            create_exclusive_in(directory.path(), name).is_err(),
            "a save never replaces a destination which already exists"
        );

        let (_, _, mut staged) =
            create_exclusive_in(directory.path(), OsStr::new(".seeddesk-save-test.partial"))
                .expect("create private staging output");
        staged.write_all(b"published whole").unwrap();
        staged.sync_all().unwrap();
        let held_directory = open_directory_nofollow(directory.path()).unwrap();
        let published = CString::new("published.mp4").unwrap();
        link_file_exclusive(&staged, &held_directory, &published)
            .expect("publish the complete held inode");
        assert_eq!(
            fs::read(directory.path().join("published.mp4")).unwrap(),
            b"published whole"
        );
        assert!(
            link_file_exclusive(&staged, &held_directory, &published).is_err(),
            "atomic publication never replaces an existing destination"
        );

        let target = directory.path().join("real");
        fs::create_dir(&target).unwrap();
        let alias = directory.path().join("alias");
        symlink(&target, &alias).unwrap();
        assert!(
            open_directory_nofollow(&alias).is_err(),
            "a destination boundary is never followed through a symlink"
        );

        let linked_leaf = directory.path().join("linked.mp4");
        symlink(directory.path().join("recording.mp4"), &linked_leaf).unwrap();
        assert!(
            open_regular_nofollow(&linked_leaf).is_err(),
            "a draft leaf is never followed through a symlink"
        );
    }
}
