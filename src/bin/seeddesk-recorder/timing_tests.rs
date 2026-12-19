//! Decode common audible and visible events after real native-wire capture
//! starts each source at a different consent-relative moment.

use super::*;
use seeddesk_sound::{recording::ConsentPcm, test_recording::Source};
use seeddesk_test_seal::media::{level, media_output, Process};

fn tone(frequency: f64) -> Vec<u8> {
    (0..4_800)
        .flat_map(|frame| {
            let value = (8_000.0
                * (frame as f64 * frequency * std::f64::consts::TAU / 48_000.0).sin())
                as i16;
            [value.to_le_bytes(), value.to_le_bytes()].concat()
        })
        .collect()
}

fn source(offset: u64, frequency: f64) -> AudioCapture {
    let scratch = CaptureScratch::new("timed.pcm").unwrap();
    let mut source = Source::new(Duration::from_millis(offset)).unwrap();
    let mut normalized = ConsentPcm::new(scratch.file.try_clone().unwrap());
    normalized
        .append(source.block(0, &[0; 1_920]).unwrap())
        .unwrap();
    for moment in [2_000, 3_000] {
        normalized
            .append(
                source
                    .block((moment - offset) * 48, &tone(frequency))
                    .unwrap(),
            )
            .unwrap();
    }
    assert_eq!(normalized.last_frame(), 3_100 * 48);
    AudioCapture {
        scratch,
        child: None,
    }
}

fn audible_marker(samples: &[u8], frequency: f64, moment: u64) -> u64 {
    // Ten-ms observations put any AAC encoder pre-echo inside the same one
    // frame tolerance as the visible event, without demanding codec exactness.
    ((moment - 200)..=(moment + 150))
        .step_by(10)
        .find(|at| {
            let begin = *at as usize * 48 * 4;
            level(&samples[begin..begin + 480 * 4], frequency) > 2_500.0
        })
        .unwrap_or_else(|| panic!("no {frequency} Hz event near {moment} ms"))
}

#[test]
fn native_source_start_offsets_preserve_common_audible_and_visible_events() {
    seeddesk_test_seal::seal_test!();
    for (video_start, microphone_start, system_start) in
        [(0, 350, 1_400), (350, 1_400, 0), (1_400, 0, 350)]
    {
        let directory = tempfile::tempdir().unwrap();
        let mut video = CaptureScratch::new("timed.mp4").unwrap();
        let mut input = Vec::new();
        let mut moments = [video_start, 2_000, 3_000, 4_000].into_iter();
        {
            let mut stream = monotonic_video::VideoStream::new(&mut input, 8, 8, 20, || {
                Duration::from_millis(moments.next().unwrap())
            })
            .unwrap();
            for color in [
                [230, 20, 20, 255],
                [20, 230, 20, 255],
                [20, 20, 230, 255],
                [20, 20, 230, 255],
            ] {
                stream.write_all(&color.repeat(64)).unwrap();
            }
        }
        let input_path = directory.path().join("native.mkv");
        seeddesk_atomic_file::write(&input_path, &input).unwrap();
        let mut command = video_encoder_command();
        command
            .args(h264::host().frame_arguments(8, 8, &video_filter(20)))
            .args([
                "-map",
                "0:v:0",
                "-c:v",
                h264::host().ffmpeg_name(),
                "-pix_fmt",
                "yuv420p",
                "-f",
                "mp4",
                "-y",
            ])
            .arg(&video.path);
        Process::spawn(
            &command,
            directory.path(),
            Some(File::open(input_path).unwrap().into()),
        )
        .finish();
        if h264::host().needs_frame_padding(8, 8) {
            video = remux_visible_video(&mut video, 8, 8).unwrap();
        }
        let mut audio = [source(microphone_start, 440.0), source(system_start, 880.0)];
        let output = draft_directory()
            .unwrap()
            .join(format!(".draft-timed-{}.mp4", uuid::Uuid::new_v4()));
        let mut file = create_exclusive_draft(&output).unwrap();
        finish_capture(
            &output,
            &mut file,
            &mut video,
            &mut audio,
            CaptureFormat {
                width: 8,
                height: 8,
                frame_rate: 20,
                quality: "balanced",
                encoder: h264::host(),
                preset: "medium",
                crf: 23,
                microphone: true,
                system: true,
            },
            4_050,
            &Mutex::new(Vec::new()),
            None,
        )
        .unwrap();
        let pictures = media_output(
            directory.path(),
            &[
                "-map",
                "0:v:0",
                "-fps_mode",
                "passthrough",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "rgba",
                "pipe:1",
            ],
            &output,
        );
        let colors = pictures
            .as_chunks::<{ 8 * 8 * 4 }>()
            .0
            .iter()
            .map(|picture| {
                let pixel = &picture[..3];
                (0..3).max_by_key(|channel| pixel[*channel]).unwrap()
            })
            .collect::<Vec<_>>();
        assert_eq!(
            colors[0], 0,
            "the first frame is held from consent, including a late video start"
        );
        let samples = media_output(
            directory.path(),
            &[
                "-map",
                "0:a:0",
                "-f",
                "s16le",
                "-acodec",
                "pcm_s16le",
                "-ar",
                "48000",
                "-ac",
                "2",
                "pipe:1",
            ],
            &output,
        );
        assert!(
            samples[..1_900 * 48 * 4]
                .as_chunks::<4>()
                .0
                .iter()
                .all(|sample| i16::from_le_bytes([sample[0], sample[1]]).abs() < 100),
            "late sources leave leading silence"
        );
        for (moment, color) in [(2_000, 1), (3_000, 2)] {
            let visual = colors.iter().position(|value| *value == color).unwrap() as u64 * 50;
            assert!(
                visual.abs_diff(moment) <= 50,
                "visible event {visual} != {moment}"
            );
            for frequency in [440.0, 880.0] {
                let audible = audible_marker(&samples, frequency, moment);
                assert!(audible.abs_diff(visual)<=50,
                    "{frequency} Hz at {audible} ms differs from picture {visual} ms; starts {video_start}/{microphone_start}/{system_start}");
            }
        }
        let mut probe = media_command(FFPROBE);
        probe
            .args([
                "-v",
                "error",
                "-show_entries",
                "stream=start_time",
                "-of",
                "json",
            ])
            .arg(&output);
        let probe: serde_json::Value =
            serde_json::from_slice(&Process::spawn(&probe, directory.path(), None).finish())
                .unwrap();
        for stream in probe["streams"].as_array().unwrap() {
            assert_eq!(stream["start_time"], "0.000000");
        }
        remove_opened_regular_draft(&output, &file).unwrap();
        fs::remove_file(sidecar_path(&output)).unwrap();
    }
}
