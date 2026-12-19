use super::*;
use std::os::unix::process::ExitStatusExt;

#[test]
fn a_run_of_refused_passphrases_makes_the_next_one_wait_longer() {
    // The floor is the broker's own: it holds however the desktop above it
    // behaves, and it is what keeps a credential check from being usable
    // as a fast guessing oracle.
    assert_eq!(
        session_authentication_cooldown(0),
        MIN_AUTHENTICATION_INTERVAL
    );
    let mut previous = Duration::ZERO;
    for rejections in 1..=4 {
        let cooldown = session_authentication_cooldown(rejections);
        assert!(
            cooldown > previous,
            "{rejections} refusals must wait longer than {}",
            rejections - 1
        );
        assert!(cooldown <= MAX_AUTHENTICATION_COOLDOWN);
        previous = cooldown;
    }
    for rejections in [8, 64, u32::MAX] {
        assert_eq!(
            session_authentication_cooldown(rejections),
            MAX_AUTHENTICATION_COOLDOWN,
            "the wait is capped rather than overflowing into eternity"
        );
    }
}

#[test]
fn a_credential_answer_names_its_outcome_and_nothing_else() {
    // This line reaches the journal, so what it may say is exactly the
    // variant: not the account, not the wait, and never the secret.
    for (outcome, name) in [
        (AuthenticationOutcome::Accepted, "accepted"),
        (
            AuthenticationOutcome::Rejected {
                retry_after_micros: 2_000_000,
            },
            "rejected",
        ),
        (
            AuthenticationOutcome::Deferred {
                retry_after_micros: 1,
            },
            "deferred",
        ),
        (
            AuthenticationOutcome::Faulted {
                fault: CredentialFault::SecretTooLong,
            },
            "secret_too_long",
        ),
        (
            AuthenticationOutcome::Faulted {
                fault: CredentialFault::Unreadable,
            },
            "unreadable",
        ),
        (
            AuthenticationOutcome::Faulted {
                fault: CredentialFault::HelperFailed,
            },
            "helper_failed",
        ),
        (
            AuthenticationOutcome::Faulted {
                fault: CredentialFault::AccountRefused,
            },
            "account_refused",
        ),
        (
            AuthenticationOutcome::Faulted {
                fault: CredentialFault::TokenExpired,
            },
            "token_expired",
        ),
        (
            AuthenticationOutcome::Faulted {
                fault: CredentialFault::AttemptsExceeded,
            },
            "attempts_exceeded",
        ),
        (
            AuthenticationOutcome::Faulted {
                fault: CredentialFault::Cancelled,
            },
            "cancelled",
        ),
        (
            AuthenticationOutcome::Faulted {
                fault: CredentialFault::TimedOut,
            },
            "timed_out",
        ),
    ] {
        assert_eq!(session_authentication_outcome_name(outcome), name);
    }
}

#[test]
fn a_capture_of_a_whole_screen_covers_its_whole_scanout() {
    let origin = rect(1920, 0, 1280, 800);
    let scanout = SmithaySize::<i32, BufferCoord>::from((1280, 800));
    assert_eq!(
        capture_crop(origin, origin, scanout, 1.0),
        SmithayRectangle::new(SmithayPoint::from((0, 0)), SmithaySize::from((1280, 800)))
    );
    // A scaled display renders more pixels than its logical size names,
    // and a capture of it must carry all of them.
    let scaled = Rect {
        width: 640,
        height: 400,
        ..origin
    };
    assert_eq!(
        capture_crop(scaled, scaled, scanout, 2.0),
        SmithayRectangle::new(SmithayPoint::from((0, 0)), SmithaySize::from((1280, 800)))
    );
}

#[test]
fn a_capture_never_reads_past_the_pixels_a_display_has() {
    let origin = rect(0, 0, 683, 384);
    // 1024x576 at scale 1.50 rounds its logical size up, so restating that
    // logical size in pixels lands past the display's last column.
    let scanout = SmithaySize::<i32, BufferCoord>::from((1024, 576));
    let crop = capture_crop(origin, origin, scanout, 1.5);
    assert_eq!(crop.loc, SmithayPoint::from((0, 0)));
    assert_eq!(crop.size, SmithaySize::from((1024, 576)));

    let corner = rect(682, 383, 1, 1);
    let crop = capture_crop(corner, origin, scanout, 1.5);
    assert!(crop.loc.x + crop.size.w <= scanout.w);
    assert!(crop.loc.y + crop.size.h <= scanout.h);
    assert!(crop.size.w > 0 && crop.size.h > 0);
}

#[test]
fn a_capture_across_displays_is_composed_at_the_finest_scale_it_reaches() {
    // The whole of a 3440x1440 at 170% beside a 3840x2160 at 200%: the
    // capture is composed at 200%, so nothing the finer display can
    // resolve is thrown away by the display beside it.
    let desktop = rect(0, 0, 3944, 1080);
    assert_eq!(
        capture_fitting_scale(desktop, 200, MAX_CAPTURE_DEVICE_PIXELS),
        200
    );
    assert_eq!(capture_device_size(desktop, 200), (7888, 2160));
    // One display's own scale is the finest a capture inside it reaches,
    // and a region measuring nothing still asks for a real buffer.
    assert_eq!(
        capture_fitting_scale(desktop, 170, MAX_CAPTURE_DEVICE_PIXELS),
        170
    );
    assert_eq!(capture_device_size(desktop, 170), (6705, 1836));
    assert_eq!(capture_device_size(rect(0, 0, 0, 0), 100), (1, 1));
}

#[test]
fn a_capture_too_large_for_a_buffer_is_reduced_rather_than_refused() {
    // A negotiated canvas supplies its own buffer budget to the fitting
    // helper. This fixture is not a global limit on the person's workload.
    let pixel_budget = 4_096_i64 * 4_096;
    let enormous = rect(0, 0, 40_000, 12_000);
    let scale = capture_fitting_scale(enormous, 200, pixel_budget);
    assert!((1..200).contains(&scale), "a reduced scale, not the finest");
    let (width, height) = capture_device_size(enormous, scale);
    assert!(width > 0 && height > 0);
    assert!(i64::from(width) * i64::from(height) <= pixel_budget);
    let (wider, taller) = capture_device_size(enormous, scale + 1);
    assert!(i64::from(wider) * i64::from(taller) > pixel_budget);
}

#[test]
fn how_much_of_a_capture_a_display_shows_is_what_picks_its_renderer() {
    let left = rect(0, 0, 1920, 1080);
    let right = Rect { x: 1920, ..left };
    let region = rect(1820, 0, 600, 1080);
    assert_eq!(overlapping_area(region, left), 100 * 1080);
    assert_eq!(overlapping_area(region, right), 500 * 1080);
    assert_eq!(overlapping_area(left, right), 0);
    assert_eq!(overlapping_area(Rect { x: 5000, ..region }, right), 0);
}

pub(super) fn paced_stream(frames_per_second: u32) -> CaptureStream {
    CaptureStream {
        capture: 1,
        application_id: "screen-recorder".to_owned(),
        service_instance: None,
        monitor_output: None,
        source: DesktopCaptureSource::DesktopRegion {
            region: rect(0, 0, 1920, 1080),
        },
        cursor_mode: DesktopCaptureCursorMode::Embedded,
        scale_percent: 100,
        width: 1920,
        height: 1080,
        frames_per_second,
        interval: Duration::from_micros(1_000_000 / u64::from(frames_per_second)),
        composed_in: Duration::ZERO,
        started: crate::clock::behaviour(),
        blackout: Duration::ZERO,
        frames: 0,
        timer: None,
        frames_out: None,
        stopping: Arc::new(AtomicBool::new(false)),
        writer: None,
        progress: None,
        process_group: None,
        runtime_directory: None,
        _socket_guard: None,
        last_frame: Arc::new(Vec::new()),
        failed: Arc::new(AtomicBool::new(false)),
        discard_queued: Arc::new(seeddesk_wait::Flag::new().unwrap()),
    }
}

#[test]
fn lock_gives_loaded_capture_finalization_its_own_bounded_budget() {
    assert_eq!(
        CAPTURE_EXCLUSIVE_FINALIZATION_TIMEOUT,
        Duration::from_secs(10),
        "a recorder that never confirms its sources closed is stopped at this bound"
    );
    assert!(
        CAPTURE_EXCLUSIVE_FINALIZATION_TIMEOUT > CAPTURE_SESSION_SHUTDOWN_TIMEOUT,
        "Lock is not constrained by the service's shorter shutdown deadline"
    );
    assert!(
        CAPTURE_EXCLUSIVE_FINALIZATION_TIMEOUT < CAPTURE_SINK_IDLE_TIMEOUT,
        "Lock still fails closed well before a capture sink's idle watchdog"
    );
}

#[test]
fn a_recorder_that_closed_its_sources_is_not_waited_for() {
    use std::os::fd::AsFd;

    let stop = Arc::new(seeddesk_wait::Flag::new().unwrap());
    let writer_stop = Arc::clone(&stop);
    let writer = seeddesk_wait::spawn(
        std::thread::Builder::new().name("test-capture-release-sources".to_owned()),
        move || {
            let _ = seeddesk_wait::ready(
                writer_stop.as_fd(),
                seeddesk_wait::Interest::Readable,
                &seeddesk_wait::Forever,
            );
        },
    )
    .unwrap();
    let progress = CaptureProgress::new().unwrap();
    progress.report(CaptureFinishStatus::SourcesClosed);
    let release = await_capture_release(&writer, Some(&progress), None, crate::clock::behaviour());
    assert_eq!(release, CaptureRelease::SourcesClosed);
    assert!(
        !writer.is_finished(),
        "the writer keeps finishing the file behind the lock"
    );
    stop.raise();
    writer.join().unwrap();
}

#[test]
fn a_finished_writer_is_joined() {
    let writer = seeddesk_wait::spawn(
        std::thread::Builder::new().name("test-capture-release-finished".to_owned()),
        || {},
    )
    .unwrap();
    let guard = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(10));
    assert!(
        writer
            .wait(&|| seeddesk_test_seal::hang_guard::remaining(guard))
            .unwrap(),
        "the trivial writer exited"
    );
    let progress = CaptureProgress::new().unwrap();
    let release = await_capture_release(&writer, Some(&progress), None, crate::clock::behaviour());
    assert_eq!(release, CaptureRelease::Finished);
    writer.join().unwrap();
}

#[test]
fn a_silent_recorder_is_overdue() {
    use std::os::fd::AsFd;

    let stop = Arc::new(seeddesk_wait::Flag::new().unwrap());
    let writer_stop = Arc::clone(&stop);
    let writer = seeddesk_wait::spawn(
        std::thread::Builder::new().name("test-capture-release-overdue".to_owned()),
        move || {
            let _ = seeddesk_wait::ready(
                writer_stop.as_fd(),
                seeddesk_wait::Interest::Readable,
                &seeddesk_wait::Forever,
            );
        },
    )
    .unwrap();
    let progress = CaptureProgress::new().unwrap();
    let release = await_capture_release(&writer, Some(&progress), None, crate::clock::behaviour());
    assert_eq!(release, CaptureRelease::Overdue);
    stop.raise();
    writer.join().unwrap();
}

#[test]
fn a_capture_stream_paces_itself_by_the_time_it_has_really_been_running() {
    let mut stream = paced_stream(30);
    let started = stream.started;
    assert_eq!(stream.frame_index_at(started), 0);
    assert_eq!(
        stream.frame_index_at(started + Duration::from_millis(33)),
        0
    );
    assert_eq!(
        stream.frame_index_at(started + Duration::from_millis(34)),
        1
    );
    assert_eq!(stream.frame_index_at(started + Duration::from_secs(1)), 30);
    // A loop that fell behind skips to the frame the clock is really in,
    // so the recording keeps the running time of what it recorded rather
    // than turning a stall into slow motion.
    stream.frames = 5;
    assert_eq!(stream.frame_index_at(started + Duration::from_secs(1)), 30);
    // But never backwards over frames already handed over, whatever a
    // clock does.
    stream.frames = 90;
    assert_eq!(stream.frame_index_at(started + Duration::from_secs(1)), 90);
    assert_eq!(stream.frame_index_at(started), 90);
    // Scanout blackout stays on the shared wall clock. The compositor
    // repeats `last_frame` while it cannot read new pixels, so audio and
    // video reach the same point when rendering resumes.
    let blacked_out = paced_stream(30);
    let started = blacked_out.started;
    assert_eq!(
        blacked_out.frame_index_at(started + Duration::from_secs(11)),
        330
    );

    // Schedule next frame on the shared clock rather than adding an interval after
    // composition/readback cost, which would slow every recording below its target rate.
    let interval = Duration::from_micros(33_333);
    let paced = paced_stream(30);
    let started = paced.started;
    assert_eq!(paced.next_frame_deadline(started), started + interval);
    assert_eq!(
        paced.next_frame_deadline(started + Duration::from_millis(10)),
        started + interval,
        "a frame that cost 10ms is still followed by the boundary it belongs to"
    );
    assert_eq!(
        paced.next_frame_deadline(started + interval),
        started + 2 * interval
    );
    // A stream too slow to meet a boundary skips to the one it can still
    // reach. Boundaries never accumulate, so falling behind cannot turn
    // into composing frames without pause.
    let late = started + Duration::from_millis(100);
    assert_eq!(paced.next_frame_deadline(late), started + 4 * interval);
    assert!(paced.next_frame_deadline(late) > late);

    let mut slow = paced_stream(30);
    let started = slow.started;
    slow.composed_in = Duration::from_millis(30);
    assert_eq!(
        slow.next_frame_deadline(started + Duration::from_millis(40)),
        started + 2 * interval
    );
    // When composition exceeds the frame interval, wait at least composed_in (aligned to a clock
    // boundary) before the next frame so slow captures do not starve the desktop event loop.
    slow.composed_in = Duration::from_millis(250);
    let finished = started + Duration::from_millis(260);
    let next = slow.next_frame_deadline(finished);
    assert!(next >= finished + Duration::from_millis(250));
    assert_eq!(next, started + 16 * interval);
    slow.composed_in = interval;
    assert_eq!(slow.next_frame_deadline(finished), started + 8 * interval);
}

#[test]
fn a_capture_canvas_fits_all_source_pixels_without_changing_the_negotiated_shape() {
    assert_eq!(
        capture_rgba_bytes(16_385, 9_000).unwrap(),
        16_385 * 9_000 * 4
    );
    assert!(capture_rgba_bytes(i32::MAX, i32::MAX).is_err());
    assert!(capture_rgba_bytes(0, 1).is_err());
    assert!(capture_rgba_bytes(-1, 1).is_err());
    assert_eq!(
        capture_canvas_picture((640, 480), (640, 480)),
        rect(0, 0, 640, 480)
    );
    assert_eq!(
        capture_canvas_picture((1280, 480), (640, 480)),
        rect(0, 120, 640, 240)
    );
    assert_eq!(
        capture_canvas_picture((320, 480), (640, 480)),
        rect(160, 0, 320, 480)
    );
    assert_eq!(
        capture_canvas_picture((1, 10000), (640, 480)),
        rect(319, 0, 1, 480)
    );
}

#[test]
fn a_background_job_reports_failure_timeout_and_cancellation() {
    let cancelled = seeddesk_wait::Flag::new().expect("a cancel flag");
    let mut failed = Command::new("/usr/bin/false")
        .spawn()
        .expect("start a bounded failing child");
    // 30s timeout avoids false failures under heavy gate fork/exec contention.
    assert_eq!(
        wait_for_background_job(&mut failed, Duration::from_secs(30), &cancelled),
        BackgroundJobOutcome::Failed
    );

    let mut slow = Command::new("/usr/bin/sleep")
        .arg("infinity")
        .spawn()
        .expect("start a child that never ends on its own");
    assert_eq!(
        wait_for_background_job(&mut slow, Duration::ZERO, &cancelled),
        BackgroundJobOutcome::TimedOut
    );

    cancelled.raise();
    let mut cancelled_child = Command::new("/usr/bin/sleep")
        .arg("infinity")
        .spawn()
        .expect("start a child to cancel");
    assert_eq!(
        wait_for_background_job(&mut cancelled_child, Duration::from_secs(1), &cancelled),
        BackgroundJobOutcome::Failed
    );
}

impl CapturePipe for Vec<u8> {
    fn wait_writable(&self, _timeout: Duration) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn stopping_a_stream_abandons_a_frame_before_writing_any_of_it() {
    let stopping = AtomicBool::new(true);
    let mut sink = Vec::new();
    assert!(!write_capture_frame(&mut sink, &[7; 64], &stopping).unwrap());
    assert!(sink.is_empty());
}

/// A script makes every write, back-pressure wait and stop observable on
/// the calling thread, independently of host scheduling.
#[derive(Debug)]
enum CapturePipeStep {
    Write(usize),
    Interrupted,
    Blocked,
    Wait { stop: bool },
}

struct ScriptedCapturePipe<'a> {
    steps: std::cell::RefCell<std::collections::VecDeque<CapturePipeStep>>,
    bytes: Vec<u8>,
    stopping: &'a AtomicBool,
}

impl Write for ScriptedCapturePipe<'_> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        match self
            .steps
            .borrow_mut()
            .pop_front()
            .expect("a scripted write")
        {
            CapturePipeStep::Write(count) => {
                self.bytes.extend_from_slice(&buffer[..count]);
                Ok(count)
            }
            CapturePipeStep::Interrupted => Err(io::ErrorKind::Interrupted.into()),
            CapturePipeStep::Blocked => Err(io::ErrorKind::WouldBlock.into()),
            step => panic!("the writer skipped a delegated wait: {step:?}"),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        panic!("a frame write does not flush the pipe")
    }
}

impl CapturePipe for ScriptedCapturePipe<'_> {
    fn wait_writable(&self, timeout: Duration) -> io::Result<()> {
        assert_eq!(timeout, Duration::from_millis(20));
        let CapturePipeStep::Wait { stop } = self
            .steps
            .borrow_mut()
            .pop_front()
            .expect("one wait for each blocked write")
        else {
            panic!("the writer waited without back pressure");
        };
        if stop {
            self.stopping.store(true, Ordering::Release);
        }
        Ok(())
    }
}

#[test]
fn a_frame_delegates_each_full_pipe_wait_and_preserves_byte_order() {
    use CapturePipeStep::*;
    let stopping = AtomicBool::new(false);
    let mut pipe = ScriptedCapturePipe {
        steps: std::cell::RefCell::new(std::collections::VecDeque::from([
            Write(2),
            Interrupted,
            Blocked,
            Wait { stop: false },
            Write(3),
            Blocked,
            Wait { stop: false },
            Write(3),
        ])),
        bytes: Vec::new(),
        stopping: &stopping,
    };
    assert!(write_capture_frame(&mut pipe, b"abcdefgh", &stopping).unwrap());
    assert_eq!(pipe.bytes, b"abcdefgh");
    assert!(pipe.steps.borrow().is_empty());
}

#[test]
fn stopping_during_a_delegated_pipe_wait_abandons_the_frame_remainder() {
    use CapturePipeStep::*;
    let stopping = AtomicBool::new(false);
    let mut pipe = ScriptedCapturePipe {
        steps: std::cell::RefCell::new(std::collections::VecDeque::from([
            Write(2),
            Blocked,
            Wait { stop: true },
        ])),
        bytes: Vec::new(),
        stopping: &stopping,
    };
    assert!(!write_capture_frame(&mut pipe, b"abcdefgh", &stopping).unwrap());
    assert_eq!(pipe.bytes, b"ab");
    assert!(pipe.steps.borrow().is_empty());
}

const CAPTURE_PIPE_TEST_PAGE: usize = 4_096;

#[track_caller]
pub(super) fn filled_nonblocking_pipe(fill_byte: u8) -> (OwnedFd, File, usize) {
    let (reader, writer) = clipboard_pipe().expect("a test pipe");
    set_nonblocking(writer.as_raw_fd()).expect("make test pipe nonblocking");
    let mut writer = File::from(writer);
    let fill = [fill_byte; CAPTURE_PIPE_TEST_PAGE];
    let mut filled = 0;
    loop {
        match writer.write(&fill) {
            Ok(0) => panic!("a live pipe must either accept bytes or become full"),
            Ok(count) => filled += count,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
            Err(error) => panic!("fill test pipe: {error}"),
        }
    }
    (reader, writer, filled)
}

/// Proves the delegated wait polls real pipe writability rather than a fixed sleep by verifying it
/// stays blocked until the reader drains the full pipe.
#[test]
fn waiting_on_a_full_capture_pipe_ends_when_its_reader_makes_room() {
    let (source, full, _) = filled_nonblocking_pipe(0);
    let descriptor = full.as_raw_fd();
    assert!(
        !wait_for_capture_pipe(descriptor, Duration::ZERO).expect("look at a full capture pipe"),
        "the wait on a full capture pipe found room nobody made"
    );
    let waiting = thread::spawn(move || wait_for_capture_pipe(descriptor, Duration::from_secs(5)));

    let mut page = [0_u8; CAPTURE_PIPE_TEST_PAGE];
    let mut source = File::from(source);
    source
        .read_exact(&mut page)
        .expect("read a page out of a full capture pipe");
    assert!(
        waiting
            .join()
            .expect("the capture pipe wait finished")
            .expect("wait for a capture pipe that has room"),
        "the wait on a full capture pipe ended without the room its reader made"
    );
    drop(full);
}

#[test]
fn a_full_live_capture_pipe_watches_and_wakes_on_revocation() {
    let (_reader, mut writer, _) = filled_nonblocking_pipe(0);
    let revoked = seeddesk_wait::Flag::new().unwrap();
    let destination = writer.as_raw_fd();
    let mut calls = 0;
    let result = write_live_capture_frame_with(&mut writer, b"next frame", &revoked, |watched| {
        calls += 1;
        assert_eq!(calls, 1, "revoked capture must not wait again");
        assert_eq!(watched.len(), 2);
        assert_eq!(watched[0].0.as_raw_fd(), destination);
        assert_eq!(watched[0].1, seeddesk_wait::Interest::Writable);
        assert_eq!(watched[1].0.as_raw_fd(), revoked.as_fd().as_raw_fd());
        assert_eq!(watched[1].1, seeddesk_wait::Interest::Readable);
        revoked.raise();
        let ready = seeddesk_wait::first_readiness(watched, &seeddesk_wait::Now)?;
        assert_eq!(ready.map(|(index, _)| index), Some(1));
        Ok(ready)
    })
    .unwrap();
    assert!(!result);
    assert_eq!(calls, 1);
}

#[test]
fn an_already_revoked_live_capture_writer_writes_nothing() {
    let (reader, writer) = clipboard_pipe().unwrap();
    let revoked = seeddesk_wait::Flag::new().unwrap();
    revoked.raise();
    assert!(!write_live_capture_frame_with(
        &mut File::from(writer),
        b"frame",
        &revoked,
        |_| panic!("an already revoked writer must not wait")
    )
    .unwrap());
    let mut bytes = Vec::new();
    File::from(reader).read_to_end(&mut bytes).unwrap();
    assert!(bytes.is_empty());
}

/// Window launches and broker-managed background halves share one ApplicationSpec entry, and
/// neither must receive the other's arguments.
#[test]
fn a_background_half_is_started_with_its_own_arguments() {
    let application = active_system_app(ApplicationSpec {
        arguments: vec![ApplicationValue::Literal {
            text: "--window".to_owned(),
        }],
        background: Some(vec![ApplicationValue::Literal {
            text: "--seeddesk-background".to_owned(),
        }]),
        ..system_app_spec("task-manager")
    });
    let arguments_of = |half| {
        registered_application_command(
            &application,
            &test_session(),
            &test_launch_surroundings(Path::new("/run/seeddesk/applications/5-task-manager")),
            Path::new("/home/seedtest/project"),
            &BTreeMap::new(),
            half,
        )
        .unwrap()
        .get_args()
        .map(OsStr::to_os_string)
        .collect::<Vec<_>>()
    };

    let window = arguments_of(ApplicationHalf::Window);
    assert!(
        window.contains(&OsString::from("--window"))
            && !window.contains(&OsString::from("--seeddesk-background")),
        "a window is started as a window:\n{window:?}"
    );
    let background = arguments_of(ApplicationHalf::Background);
    assert!(
        background.contains(&OsString::from("--seeddesk-background"))
            && !background.contains(&OsString::from("--window")),
        "a background half is started as a background half:\n{background:?}"
    );
}

#[test]
fn a_background_half_that_never_stays_up_is_given_up_on() {
    let mut history = BackgroundHalfHistory::started(crate::clock::behaviour());
    let crashed = ExitStatus::from_raw(1 << 8);
    for _ in 1..MAX_BRIEF_BACKGROUND_HALF_ENDINGS {
        assert_eq!(
            history.ended(Some(crashed), Duration::from_millis(20)),
            BackgroundHalfNext::Again
        );
        assert!(history.abandoned.is_none());
    }
    assert!(matches!(
        history.ended(Some(crashed), Duration::from_millis(20)),
        BackgroundHalfNext::Stop(_)
    ));
    assert!(history.abandoned.is_some());
}

/// A run that stays up resets prior immediate-crash history so subsequent exits always restart.
#[test]
fn a_background_half_that_lasted_is_always_started_again() {
    let mut history = BackgroundHalfHistory::started(crate::clock::behaviour());
    let crashed = ExitStatus::from_raw(9);
    for _ in 0..MAX_BRIEF_BACKGROUND_HALF_ENDINGS * 3 {
        assert_eq!(
            history.ended(Some(crashed), BACKGROUND_HALF_SETTLED),
            BackgroundHalfNext::Again
        );
    }
    assert!(history.abandoned.is_none());
}

/// A half that exits zero has said its work is done. The measurement below
/// `apps/` ends exactly this way when it finds another of itself already
/// measuring, and starting a third would be a spin rather than a repair.
#[test]
fn a_background_half_that_ended_cleanly_is_left_alone() {
    let mut history = BackgroundHalfHistory::started(crate::clock::behaviour());
    assert!(matches!(
        history.ended(Some(ExitStatus::from_raw(0)), Duration::from_millis(5)),
        BackgroundHalfNext::Stop(_)
    ));
    assert!(!history.due(crate::clock::behaviour() + BACKGROUND_HALF_RESTART_DELAY * 100));
}

/// Being gone is not enough to be started again: a half is started on a
/// delay, or a program that fails while starting would be started as fast
/// as the loop turns.
#[test]
fn another_background_half_waits_out_the_delay() {
    let started = crate::clock::behaviour();
    let mut history = BackgroundHalfHistory::started(started);
    history.running = true;
    assert!(!history.due(started + BACKGROUND_HALF_RESTART_DELAY * 2));
    assert_eq!(
        history.ended(None, Duration::from_millis(1)),
        BackgroundHalfNext::Again
    );
    assert!(!history.due(started));
    assert!(!history.due(started + BACKGROUND_HALF_RESTART_DELAY / 2));
    assert!(history.due(started + BACKGROUND_HALF_RESTART_DELAY));
}

#[test]
fn capture_audio_reports_deliver_each_selected_source_immediately_and_keep_final_details() {
    use crate::desktop_protocol::{DesktopCaptureAudioLoss, DesktopCaptureAudioSource};
    let microphone = DesktopCaptureAudioLoss {
        source: DesktopCaptureAudioSource::Microphone,
        from_millis: 3125,
    };
    let system = DesktopCaptureAudioLoss {
        source: DesktopCaptureAudioSource::System,
        from_millis: 9750,
    };
    let mut bytes = vec![b'x'; 8192];
    bytes.extend_from_slice(b"\nnot JSON\n");
    for loss in [microphone, microphone, system] {
        serde_json::to_writer(&mut bytes, &loss).unwrap();
        bytes.push(b'\n');
    }
    let mut delivered = Vec::new();
    let final_details = read_capture_audio_reports(bytes.as_slice(), |loss| delivered.push(loss));
    assert_eq!(delivered, vec![microphone, system]);
    assert_eq!(final_details, delivered);
}

#[test]
fn a_slow_finishing_recorder_keeps_its_lease_while_a_stalled_one_expires() {
    let fixture = tempfile::tempdir().unwrap();
    let clock = crate::clock::harness::HarnessClock::install(fixture.path());
    clock.opt_in_watchdog(crate::clock::Watchdog::named("broker.capture_sink_exit"));
    let progress = CaptureProgress::new().unwrap();
    let mut watchdog = CaptureFinishWatchdog::new(0);
    // A fake recorder advances its output every twenty seconds. Its total
    // finishing time is several old thirty-second deadlines.
    for sequence in 1..=12 {
        clock.advance(Duration::from_secs(20));
        progress.report(CaptureFinishStatus::Progress { sequence });
        assert!(watchdog.observe(progress.sequence()));
    }
    clock.advance(Duration::from_secs(29));
    progress.report(CaptureFinishStatus::Progress { sequence: 12 });
    assert!(
        watchdog.observe(progress.sequence()),
        "repeated progress values add no time"
    );
    clock.advance(Duration::from_secs(1));
    assert!(
        !watchdog.observe(progress.sequence()),
        "a stalled recorder is stopped at its idle bound"
    );
}

#[test]
fn capture_reports_keep_audio_details_and_deliver_typed_finishing_progress_and_failure() {
    let mut delivered = Vec::new();
    let input = b"{\"recording\":\"sources_closed\"}\n{\"recording\":\"progress\",\"sequence\":1}\n{\"source\":\"microphone\",\"from_millis\":300}\n{\"recording\":\"kept\",\"reason\":\"storage\"}\n";
    let losses = read_capture_reports(input.as_slice(), |_| {}, |status| delivered.push(status));
    assert_eq!(losses.len(), 1);
    assert_eq!(
        delivered,
        vec![
            CaptureFinishStatus::SourcesClosed,
            CaptureFinishStatus::Progress { sequence: 1 },
            CaptureFinishStatus::Kept {
                reason: CaptureFinishFailure::Storage
            }
        ]
    );
}

#[test]
fn background_work_startup_keeps_session_and_service_checks_fatal_while_cgroup_is_best_effort() {
    use crate::broker_credentials::BrokerCredentials;
    use crate::resource_control::{BackgroundWorkControl, BackgroundWorkState};
    use std::cell::Cell;

    let uid = unsafe { libc::geteuid() };
    let missing_group = Path::new("/nonexistent/seeddesk-background-work.service");
    let call = |session_uid: u32,
                serves: fn(u32) -> Result<bool>,
                adopt: fn(&Path) -> Result<BackgroundWorkControl>| {
        insert_background_work_source_with(
            session_uid,
            BrokerCredentials::from_effective_uid(uid),
            serves,
            missing_group,
            |_| {},
            adopt,
        )
    };
    let run_fatal = |session_uid: u32, serves: fn(u32) -> Result<bool>| {
        let cgroup_checked = Cell::new(false);
        let err = insert_background_work_source_with(
            session_uid,
            BrokerCredentials::from_effective_uid(uid),
            serves,
            missing_group,
            |_| {},
            |_| {
                cgroup_checked.set(true);
                bail!("cgroup missing")
            },
        )
        .unwrap_err();
        (err, cgroup_checked.get())
    };

    let (err, checked) = run_fatal(uid.saturating_add(1), |_| Ok(true));
    assert!(
        !checked,
        "validate_session must fail before cgroup adoption"
    );
    assert!(
        format!("{err:#}").contains("account") || format!("{err:#}").contains("uid"),
        "unexpected session error: {err:#}"
    );

    let (err, checked) = run_fatal(uid, |_| Err(anyhow!("privileged service unreachable")));
    assert!(
        !checked,
        "privileged_service::serves error must fail before cgroup adoption"
    );
    assert!(format!("{err:#}").contains("privileged service"), "{err:#}");

    let (err, checked) = run_fatal(uid, |_| Ok(false));
    assert!(
        !checked,
        "privileged_service::serves refusal must fail before cgroup adoption"
    );
    assert!(
        format!("{err:#}").contains("does not serve this account"),
        "{err:#}"
    );

    let state = call(
        uid,
        |_| Ok(true),
        |_| bail!("background-work cgroup is absent"),
    )
    .unwrap();
    match &state {
        BackgroundWorkState::Unavailable(unavailable) => {
            assert!(
                unavailable
                    .reason
                    .contains("background-work cgroup is absent"),
                "{}",
                unavailable.reason
            );
        }
        BackgroundWorkState::Available(_) => panic!("expected Unavailable state"),
    }
    assert!(!crate::privileged_service::background_ready_for(uid));

    let state = call(
        uid,
        |_| Ok(true),
        |_| Ok(BackgroundWorkControl::available_for_test()),
    )
    .unwrap();
    assert!(state.is_available());
    // Restore global flag so parallel tests in this binary are unaffected.
    crate::privileged_service::set_background_group_available(true);
}

#[test]
fn process_priority_niceness_works_without_background_cpu_partition() {
    use crate::dedicated_cores::{CoresAnswer, CoresOutcome, CoresRequest, Wanted, ANSWER_BYTES};
    use crate::process_priority::{PriorityOutcome, PriorityRequest};

    let dir = tempfile::tempdir().unwrap();
    let socket_path = dir.path().join("process-priority.sock");
    let uid = unsafe { libc::geteuid() };
    let _handle = insert_process_priority_source_at(&socket_path, uid, None).unwrap();

    struct KilledChild(Child);
    impl Drop for KilledChild {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let child = KilledChild(
        Command::new("/bin/sleep")
            .arg("infinity")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let pid = child.0.id();
    let start_ticks = process_start_ticks(pid).unwrap();
    let exchange = |payload: &[u8], out: &mut [u8]| {
        let mut stream = UnixStream::connect(&socket_path).unwrap();
        stream.write_all(payload).unwrap();
        stream.read_exact(out).unwrap();
    };

    // Priority requests still run when cpus is None: a stale start_ticks returning Gone proves
    // peer-UID auth, PriorityRequest decoding, and /proc pinning all executed.
    let mut reply = [0u8; 1];
    exchange(
        &PriorityRequest {
            pid,
            start_ticks: start_ticks.saturating_add(1),
            nice: 10,
        }
        .encode(),
        &mut reply,
    );
    assert_eq!(
        PriorityOutcome::from_byte(reply[0]),
        Some(PriorityOutcome::Gone)
    );

    exchange(
        &PriorityRequest {
            pid,
            start_ticks,
            nice: 99,
        }
        .encode(),
        &mut reply,
    );
    assert_eq!(
        PriorityOutcome::from_byte(reply[0]),
        Some(PriorityOutcome::Malformed)
    );

    let mut answer_bytes = [0u8; ANSWER_BYTES];
    exchange(
        &CoresRequest {
            pid,
            start_ticks,
            wanted: Wanted::Ask,
        }
        .encode(),
        &mut answer_bytes,
    );
    let decoded = CoresAnswer::decode(answer_bytes).unwrap();
    assert_eq!(decoded.outcome, CoresOutcome::Unavailable);

    drop(child);
}

/// A listener on a thread of its own that cannot accept for want of
/// descriptors pauses instead of spinning or stopping, and serves the
/// connection that waited once a descriptor is free.
mod full_table {
    use super::*;
    use crate::compositor::wayland_client::full_table_tests::fill_descriptors;

    fn await_listener_pause() {
        let guard = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(120));
        assert!(
            listener_pauses::await_pause(&|| seeddesk_test_seal::hang_guard::remaining(guard)),
            "the listener never paused for want of descriptors"
        );
    }

    fn served(mut connection: UnixStream) -> Vec<u8> {
        connection
            .set_read_timeout(Some(Duration::from_secs(120)))
            .unwrap();
        let mut answer = Vec::new();
        connection.read_to_end(&mut answer).unwrap();
        answer
    }

    fn own_uid() -> u32 {
        // SAFETY: getuid has no preconditions.
        unsafe { libc::getuid() }
    }

    #[test]
    fn process_priority_pauses_on_a_full_table_and_serves_once_a_descriptor_frees() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("priority");
        let listener = UnixListener::bind(&path).unwrap();
        let mut caller = UnixStream::connect(&path).unwrap();
        // Decodes as no request, so the answer is that it was malformed and
        // nothing is reniced.
        caller.write_all(&[0_u8; 20]).unwrap();
        let held = fill_descriptors();
        let uid = own_uid();
        // Started only now, so its first accept finds the table full.
        thread::Builder::new()
            .name("seeddesk-process-priority".to_owned())
            .spawn(move || serve_process_priority(&listener, uid, &Mutex::new(None)))
            .unwrap();
        await_listener_pause();
        drop(held);
        assert!(!served(caller).is_empty(), "the caller was not answered");
    }

    #[test]
    fn session_control_pauses_on_a_full_table_and_serves_once_a_descriptor_frees() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("session-control");
        let listener = UnixListener::bind(&path).unwrap();
        let (sender, _notifications) = channel::channel::<SessionControlNotification>();
        let caller = UnixStream::connect(&path).unwrap();
        let held = fill_descriptors();
        thread::Builder::new()
            .name("seeddesk-session-control".to_owned())
            .spawn(move || serve_application_session_control(&listener, &sender))
            .unwrap();
        await_listener_pause();
        drop(held);
        // The notification is the connection itself, which ends once taken.
        assert!(served(caller).is_empty());
    }

    #[test]
    fn the_service_relay_pauses_on_a_full_table_and_serves_once_a_descriptor_frees() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("desktop-service");
        let uid = own_uid();
        // A blocking packet listener of the relay's kind, bound here: the
        // relay's own binding asks for a directory of the session's user.
        let listener = rustix::net::socket_with(
            rustix::net::AddressFamily::UNIX,
            rustix::net::SocketType::SEQPACKET,
            rustix::net::SocketFlags::CLOEXEC,
            None,
        )
        .unwrap();
        rustix::net::bind(&listener, &rustix::net::SocketAddrUnix::new(&path).unwrap()).unwrap();
        rustix::net::listen(&listener, 8).unwrap();
        let (sender, _calls) = channel::sync_channel(4);
        let caller = rustix::net::socket_with(
            rustix::net::AddressFamily::UNIX,
            rustix::net::SocketType::SEQPACKET,
            rustix::net::SocketFlags::CLOEXEC,
            None,
        )
        .unwrap();
        rustix::net::connect(&caller, &rustix::net::SocketAddrUnix::new(&path).unwrap()).unwrap();
        // One whole packet the relay refuses: too short to carry a call.
        rustix::io::write(&caller, &[0_u8]).unwrap();
        let held = fill_descriptors();
        read_desktop_service_calls(listener, uid, sender).unwrap();
        await_listener_pause();
        drop(held);
        assert!(served(UnixStream::from(caller)).is_empty());
    }
}
