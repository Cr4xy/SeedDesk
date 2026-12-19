//! A real portal-approved broker composition feeds the real recorder and saver.
//! The probe supplies Wayland buffers, never capture or encoder input bytes.

use super::private_bus::launch_terminal;
use super::probe::Probe;
use super::reload_services::PORTAL_POLICY_WIRE_VERSION;
use super::*;
use seeddesk_test_seal::media::{self, Process, Pulse, RecordingSpec, MICROPHONE, SYSTEM};
use serde_json::json;

const OUTPUT: &str = "Virtual-1";
const HANDLE: &str = "/org/freedesktop/portal/desktop/session/1_2/composed";
const WIDTH: usize = 640;
const HEIGHT: usize = 480;
const CROP_WIDTH: usize = 128;
const CROP_HEIGHT: usize = 96;
const BACKGROUND: [u8; 4] = [48, 48, 48, 255];
const ANCHOR: [u8; 4] = [220, 220, 220, 255];
const COLORS: [[[u8; 4]; 2]; 3] = [
    [[230, 20, 20, 255], [20, 210, 210, 255]],
    [[20, 230, 20, 255], [210, 20, 210, 255]],
    [[20, 20, 230, 255], [210, 210, 20, 255]],
];

fn policy_call(
    session: &mut HeadlessSession,
    launch: &launches::StartedLaunch,
    call: serde_json::Value,
    destination: Option<OwnedFd>,
) -> ServiceCall {
    let mut ends = [0; 2];
    // SAFETY: the array holds the two new descriptors, each immediately owned.
    assert_eq!(
        unsafe {
            libc::socketpair(
                libc::AF_UNIX,
                libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
                0,
                ends.as_mut_ptr(),
            )
        },
        0
    );
    let (caller, connection) =
        unsafe { (OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1])) };
    // As in call_desktop_service_as, the fixture binds its protocol peer to the
    // declared stand-in launch. Admission, consent, descriptor consumption and
    // capture lifecycle after this boundary remain production broker/generation.
    session.runtime.accept_desktop_service_request_as(
        IncomingServiceCall {
            connection,
            peer_pid: std::process::id(),
            delegated_pid: None,
            delegated_process: None,
            register_principal_relay: false,
            register_launch_bus: false,
            thread_authority: false,
            active_desktop: false,
            body: serde_json::to_vec(&json!({"version": PORTAL_POLICY_WIRE_VERSION, "call": call}))
                .unwrap(),
            descriptor: destination,
        },
        ApplicationConnectionIdentity {
            application_id: launch.application_id.clone(),
            launch_pid: launches::launch_pid(launch.serial),
            instance: DesktopApplicationInstance::Launch {
                serial: launch.serial,
            },
            launch_context: launch.launch_context,
            clipboard_without_focus: launch.clipboard_without_focus,
            desktop_tools: launch.desktop_tools,
        },
    );
    session.settle();
    ServiceCall { caller }
}

fn answer(session: &mut HeadlessSession, call: &ServiceCall) -> serde_json::Value {
    let response: serde_json::Value = serde_json::from_slice(&session.answer(call)).unwrap();
    assert_eq!(response["version"], PORTAL_POLICY_WIRE_VERSION);
    response["reply"].clone()
}

fn approve_monitor(session: &mut HeadlessSession, launch: &launches::StartedLaunch) -> u64 {
    for call in [
        json!({"operation": "create_session", "request_handle": "/org/freedesktop/portal/desktop/request/1_2/create", "session_handle": HANDLE}),
        json!({"operation": "select_sources", "request_handle": "/org/freedesktop/portal/desktop/request/1_2/select", "session_handle": HANDLE, "source_types": 1, "multiple": false, "cursor_mode": 1, "persist_mode": 0}),
    ] {
        let pending = policy_call(session, launch, call, None);
        assert_eq!(answer(session, &pending), json!({"outcome": "accepted"}));
    }
    let pending = policy_call(
        session,
        launch,
        json!({"operation": "start", "request_handle": "/org/freedesktop/portal/desktop/request/1_2/start", "session_handle": HANDLE}),
        None,
    );
    // The picker settles before it takes input, and draws its card and Share
    // inactive meanwhile.
    session.advance(Duration::from_millis(500));
    // The production picker has no semantic controls. Match its complete
    // one-monitor card/Cancel/Share geometry, as the retained portal test does.
    let mut controls = session
        .runtime
        .wayland
        .desktop_scene
        .iter()
        .filter(|element| {
            element.pointer_opaque && matches!(element.rgba, [44, 44, 44, 255] | [62, 62, 62, 255])
        })
        .map(|element| element.rectangle)
        .collect::<Vec<_>>();
    controls.sort_by_key(|rectangle| (rectangle.y, rectangle.x));
    let [source, _cancel, share] = controls.as_slice() else {
        panic!("the monitor picker must expose exactly its card and two buttons")
    };
    assert!(source.width > share.width && source.y < share.y);
    let middle = |rectangle: SceneRect| {
        let unit = f64::from(crate::desktop_protocol::SCENE_UNITS_PER_PIXEL);
        crate::model::Point {
            x: (f64::from(rectangle.x) + f64::from(rectangle.width) / 2.0) / unit,
            y: (f64::from(rectangle.y) + f64::from(rectangle.height) / 2.0) / unit,
        }
    };
    session.click(middle(*source));
    assert_eq!(
        session.generation_state()["portal_picker"]["selected"],
        json!({"source": "monitor", "display": OUTPUT})
    );
    session.click(middle(*share));
    let approval = answer(session, &pending);
    assert_eq!(approval["outcome"], "capture_approved");
    assert_eq!(approval["scale_percent"], 100);
    assert_eq!(approval["frames_per_second"], 30);
    approval["capture"].as_u64().unwrap()
}

fn fill(pixels: &mut [u8], width: usize, rectangle: Rect, color: [u8; 4]) {
    for y in rectangle.y..rectangle.bottom() {
        for x in rectangle.x..rectangle.right() {
            let offset = (y as usize * width + x as usize) * 4;
            pixels[offset..offset + 4].copy_from_slice(&color);
        }
    }
}

fn paint(session: &mut HeadlessSession, client: &mut Probe, window: usize, stage: usize) {
    let (width, height) = client.buffer_size(window);
    assert!(width >= 160 && height >= 128);
    let mut pixels = BACKGROUND.repeat((width * height) as usize);
    // The recorded crop begins at (16,16) in the real client. Two colored
    // islands plus an asymmetric lower bar distinguish flat marker pixels,
    // stale buffers, channel swaps and vertical/horizontal misplacement.
    for (rectangle, color) in [
        (
            Rect {
                x: 24,
                y: 24,
                width: 32,
                height: 24,
            },
            COLORS[stage][0],
        ),
        (
            Rect {
                x: 96,
                y: 24,
                width: 32,
                height: 24,
            },
            COLORS[stage][1],
        ),
        (
            Rect {
                x: 24,
                y: 80,
                width: 104,
                height: 16,
            },
            ANCHOR,
        ),
    ] {
        fill(&mut pixels, width as usize, rectangle, color);
    }
    client.draw_rgba(session, window, &pixels);
}

fn patch_matches(
    pixels: &[u8],
    width: usize,
    rectangle: Rect,
    color: [u8; 4],
    tolerance: u8,
) -> bool {
    (rectangle.y..rectangle.bottom()).all(|y| {
        (rectangle.x..rectangle.right()).all(|x| {
            let offset = (y as usize * width + x as usize) * 4;
            (0..3).all(|channel| pixels[offset + channel].abs_diff(color[channel]) <= tolerance)
        })
    })
}

fn pattern_matches(
    pixels: &[u8],
    width: usize,
    origin: (i32, i32),
    stage: usize,
    tolerance: u8,
) -> bool {
    pattern_matches_encoded(pixels, width, origin, stage, tolerance, |color| color)
}

fn pattern_matches_encoded(
    pixels: &[u8],
    width: usize,
    origin: (i32, i32),
    stage: usize,
    tolerance: u8,
    encode: fn([u8; 4]) -> [u8; 4],
) -> bool {
    [
        (
            Rect {
                x: 12,
                y: 12,
                width: 24,
                height: 16,
            },
            COLORS[stage][0],
        ),
        (
            Rect {
                x: 84,
                y: 12,
                width: 24,
                height: 16,
            },
            COLORS[stage][1],
        ),
        (
            Rect {
                x: 12,
                y: 68,
                width: 96,
                height: 8,
            },
            ANCHOR,
        ),
        (
            Rect {
                x: 48,
                y: 40,
                width: 16,
                height: 16,
            },
            BACKGROUND,
        ),
    ]
    .into_iter()
    .all(|(mut rectangle, color)| {
        rectangle.x += origin.0;
        rectangle.y += origin.1;
        patch_matches(pixels, width, rectangle, encode(color), tolerance)
    })
}

fn ordered_video(pixels: &[u8]) -> bool {
    let frame_bytes = CROP_WIDTH * CROP_HEIGHT * 4;
    if pixels.is_empty() || !pixels.len().is_multiple_of(frame_bytes) {
        return false;
    }
    let mut previous = None;
    for frame in pixels.chunks_exact(frame_bytes) {
        let Some(stage) = (0..COLORS.len()).find(|stage| {
            pattern_matches_encoded(
                frame,
                CROP_WIDTH,
                (0, 0),
                *stage,
                12,
                super::media_services::recorded_color,
            )
        }) else {
            return false;
        };
        if match previous {
            None => stage != 0,
            Some(previous) => stage != previous && stage != previous + 1,
        } {
            return false;
        }
        previous = Some(stage);
    }
    // In particular, once the final marker appears, the complete suffix must
    // retain it. Earlier valid patterns cannot masquerade as the held tail.
    previous == Some(COLORS.len() - 1)
}

fn probe_saved(directory: &Path, saved: &Path, duration_millis: u64) {
    let mut command = Command::new("/usr/bin/ffprobe");
    command
        .env("LC_ALL", "C")
        .args([
            "-v",
            "error",
            "-show_streams",
            "-show_format",
            "-of",
            "json",
        ])
        .arg(saved);
    let probe: serde_json::Value =
        serde_json::from_slice(&Process::spawn(&command, directory, None).finish()).unwrap();
    let streams = probe["streams"].as_array().unwrap();
    assert_eq!(streams.len(), 2, "one H.264 video and one opted-in AAC mix");
    let video = streams
        .iter()
        .find(|stream| stream["codec_type"] == "video")
        .unwrap();
    let audio = streams
        .iter()
        .find(|stream| stream["codec_type"] == "audio")
        .unwrap();
    assert_eq!(video["codec_name"], "h264");
    assert_eq!(video["pix_fmt"], "yuv420p");
    assert_eq!(video["color_primaries"], "bt709");
    assert_eq!(video["color_transfer"], "bt709");
    assert_eq!(video["color_space"], "bt709");
    assert_eq!(video["color_range"], "tv");
    assert_eq!(video["width"], WIDTH);
    assert_eq!(video["height"], HEIGHT);
    assert_eq!(video["r_frame_rate"], "30/1");
    let duration = video["duration"].as_str().unwrap().parse::<f64>().unwrap();
    assert!((duration * 1000.0 - duration_millis as f64).abs() <= 1000.0 / 30.0 + 1.0);
    assert_eq!(audio["codec_name"], "aac");
    let audio_start = audio["start_time"]
        .as_str()
        .unwrap()
        .parse::<f64>()
        .unwrap();
    let audio_duration = audio["duration"].as_str().unwrap().parse::<f64>().unwrap();
    assert!(audio_start.abs() < 0.001 && (audio_duration - duration).abs() < 0.025);
}

#[test]
fn broker_composed_frames_reach_the_real_recorder_decode_save_and_retirement() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::new(&[VirtualDisplay::new(
            OUTPUT,
            u16::try_from(WIDTH).unwrap(),
            u16::try_from(HEIGHT).unwrap(),
        )])
        .application(launches::StandIn::seedterm())
        .capture_logs(),
    );
    session.enable_software_rendering();
    assert!(!session.runtime.virtual_capture_enabled());
    let launch = launch_terminal(&mut session);
    let mut client = session.connect_launch(&launch);
    let window = client.create_window(&mut session, "Composed recording", (320, 240), None);
    let canonical = session.window_id("Composed recording");
    let capture = approve_monitor(&mut session, &launch);
    session.move_pointer(crate::model::Point { x: 620.0, y: 460.0 });
    paint(&mut session, &mut client, window, 0);
    let content = session.client_rectangle(canonical);
    let origin = (content.x + 16, content.y + 16);
    assert!(origin.0 >= 0 && origin.1 >= 0);
    assert!(origin.0 + CROP_WIDTH as i32 <= WIDTH as i32);
    assert!(origin.1 + CROP_HEIGHT as i32 <= HEIGHT as i32);
    let original_commit = session.window_buffer_commit(canonical).unwrap();
    let original_output = session.render_output(OUTPUT);
    assert!(original_output.surfaces.contains(&original_commit));
    assert!(pattern_matches(
        &original_output.pixels,
        WIDTH,
        origin,
        0,
        0
    ));

    let mut pulse = Pulse::start();
    let started = session.clock.elapsed();
    let mut recording = session.start_recording(
        &pulse,
        RecordingSpec {
            microphone: true,
            system: true,
            quality: "balanced",
            width: WIDTH,
            height: HEIGHT,
            rate: 30,
        },
    );
    let source_outputs = recording.connected(&pulse, &[MICROPHONE, SYSTEM]);
    assert_eq!(source_outputs.len(), 2);
    let microphone = media::pcm(&recording.sources()[0]);
    pulse.assert_unfed_microphone(&microphone);
    pulse.feed_microphone_clocked(440.0, 48_000 * 6, |supplied| {
        session.clock.advance(
            supplied
                .checked_sub(session.clock.elapsed() - started)
                .unwrap(),
        );
    });
    pulse.prove_output_tone();
    // Connection and the first second of bytes can precede actual playback.
    // Observe a complete tone interval in each exact recorder's PCM instead
    // of assuming its startup prefix already contains that tone.
    recording.await_tones(&[440.0, 880.0]);
    let video_start = session.clock.elapsed() - started;

    // Move, never duplicate, the sole writer through the actual portal service
    // request. This scenario never invokes the fixture's manual frame methods.
    let pending = policy_call(
        &mut session,
        &launch,
        json!({"operation": "begin_stream", "session_handle": HANDLE, "capture": capture}),
        Some(recording.take_capture_writer()),
    );
    assert_eq!(
        answer(&mut session, &pending),
        json!({"outcome": "stream_started", "width": WIDTH, "height": HEIGHT})
    );
    assert_eq!(session.runtime.capture_streams.len(), 1);
    let stream = &session.runtime.capture_streams[0];
    assert_eq!(stream.capture, capture);
    assert_eq!(
        stream.source,
        DesktopCaptureSource::Monitor {
            display: OUTPUT.to_owned(),
            region: session.layout()[0],
        }
    );
    assert_eq!(stream.cursor_mode, DesktopCaptureCursorMode::Hidden);
    assert_eq!((stream.width, stream.height), (WIDTH as u32, HEIGHT as u32));
    assert_eq!(stream.frames_per_second, 30);
    assert_eq!(stream.scale_percent, 100);
    assert_eq!(
        stream.service_instance,
        Some(DesktopApplicationInstance::Launch {
            serial: launch.serial
        })
    );
    assert_eq!(stream.frames, 1);
    assert_eq!(stream.started, crate::clock::behaviour());
    let interval = stream.interval;
    assert_eq!(interval, Duration::from_micros(1_000_000 / 30));
    let first_capture = Arc::clone(&stream.last_frame);
    assert!(pattern_matches(&first_capture, WIDTH, origin, 0, 0));
    assert!(
        !recording.packet_observer_exists(),
        "encoder startup is still held"
    );

    // A newer real client commit and actual completed GLES image at the same
    // time must not replace the broker's already queued first composition.
    paint(&mut session, &mut client, window, 1);
    let later_commit = session.window_buffer_commit(canonical).unwrap();
    assert_ne!(later_commit, original_commit);
    let later_output = session.render_output(OUTPUT);
    assert!(later_output.surfaces.contains(&later_commit));
    assert!(!later_output.surfaces.contains(&original_commit));
    assert!(pattern_matches(&later_output.pixels, WIDTH, origin, 1, 0));
    session.settle();
    assert_eq!(session.clock.elapsed(), started + video_start);
    assert_eq!(session.runtime.capture_streams[0].frames, 1);
    assert!(Arc::ptr_eq(
        &first_capture,
        &session.runtime.capture_streams[0].last_frame
    ));
    assert!(pattern_matches(&first_capture, WIDTH, origin, 0, 0));
    recording.release_encoder();
    assert_eq!(
        recording.accepted_frame(),
        u64::try_from(video_start.as_millis()).unwrap()
    );

    // Exactly one capture is pending at each unique timestamp. The previous
    // recorder receipt is consumed before time can create the next frame.
    // Therefore a late receipt cannot satisfy a different frame's wait.
    const LAST_FRAME: u32 = 90;
    for index in 1..=LAST_FRAME {
        if index == 60 {
            paint(&mut session, &mut client, window, 2);
            let commit = session.window_buffer_commit(canonical).unwrap();
            let output = session.render_output(OUTPUT);
            assert!(output.surfaces.contains(&commit));
            assert!(pattern_matches(&output.pixels, WIDTH, origin, 2, 0));
        }
        session.advance(interval);
        assert_eq!(session.runtime.capture_streams.len(), 1);
        let stream = &session.runtime.capture_streams[0];
        assert_eq!(stream.capture, capture);
        assert_eq!(stream.frames, u64::from(index) + 1);
        assert!(pattern_matches(
            &stream.last_frame,
            WIDTH,
            origin,
            if index < 60 { 1 } else { 2 },
            0
        ));
        let millis = u64::try_from((video_start + interval * index).as_millis()).unwrap();
        assert_eq!(recording.accepted_frame(), millis);
        assert_eq!(
            session.clock.elapsed() - started,
            video_start + interval * index
        );
    }
    recording.await_encoded_packet();

    // Hold the capture clock across close so its first loop turn cannot compose an overdue frame
    // and race the close.
    pulse.pause();
    session.hold_capture_clock();
    session.clock.advance(Duration::from_secs(2));
    let duration_millis = u64::try_from((session.clock.elapsed() - started).as_millis()).unwrap();
    let closing = policy_call(
        &mut session,
        &launch,
        json!({"operation": "close_session", "session_handle": HANDLE}),
        None,
    );
    assert_eq!(
        answer(&mut session, &closing),
        json!({"outcome": "accepted"})
    );
    session.wait_for("the exact broker capture writer's completion", |session| {
        session.runtime.capture_streams.is_empty()
    });
    assert!(session.runtime.wayland.desktop_captures.is_empty());
    session.release_capture_clock();
    let ended = session.logged("capture_stream_ended");
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0]["capture"], capture);
    assert_eq!(ended[0]["frames"], u64::from(LAST_FRAME) + 1);
    assert_eq!(ended[0]["outcome"], "completed");
    recording.await_recorder_exit();
    pulse.resume();
    let saved = recording.finish_and_save(&pulse);
    assert!(pulse.source_outputs().is_empty());
    probe_saved(session.directory.path(), &saved, duration_millis);

    let crop = format!(
        "crop={CROP_WIDTH}:{CROP_HEIGHT}:{}:{},scale=in_color_matrix=bt709:in_range=tv:out_range=pc",
        origin.0, origin.1
    );
    let decoded = media::media_output(
        session.directory.path(),
        &[
            "-map", "0:v:0", "-vf", &crop, "-f", "rawvideo", "-pix_fmt", "rgba", "pipe:1",
        ],
        &saved,
    );
    assert!(
        ordered_video(&decoded),
        "the saved video lost the ordered composed spatial patterns or final suffix"
    );
    let frame_bytes = CROP_WIDTH * CROP_HEIGHT * 4;
    let frames = decoded.len() / frame_bytes;
    assert!(
        frames > LAST_FRAME as usize + 1,
        "the two-second held tail was not encoded"
    );
    // Run the same oracle against broken pixels while retaining all successful
    // codec, timing, source and capture evidence. Neither freshness metadata nor
    // expected stage order can make a stale/flat image into broker composition.
    assert!(!ordered_video(&decoded[..frame_bytes].repeat(frames)));
    let flat = (0..frames)
        .flat_map(|index| COLORS[(index * 3 / frames).min(2)][0].repeat(CROP_WIDTH * CROP_HEIGHT))
        .collect::<Vec<_>>();
    assert!(!ordered_video(&flat));
    let mut regressed_tail = decoded.clone();
    regressed_tail[(frames - 1) * frame_bytes..].copy_from_slice(&decoded[..frame_bytes]);
    assert!(
        !ordered_video(&regressed_tail),
        "an earlier valid marker cannot pass as the final tail"
    );
    let audio = media::media_output(
        session.directory.path(),
        &[
            "-map", "0:a:0", "-f", "s16le", "-ac", "2", "-ar", "48000", "pipe:1",
        ],
        &saved,
    );
    assert!(audio.len() >= 48_000 * 4);
    for frequency in [440.0, 880.0] {
        assert!(media::peak_level(&audio, frequency) > 1_000.0);
    }
    fs::remove_file(saved).unwrap();
    pulse.stop();
}
